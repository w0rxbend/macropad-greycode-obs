use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use futures_util::future::join_all;
use futures_util::StreamExt;
use greycode_obs_protocol::{BoundedStr, SetToast, ToastLevel};
use obws::client::{ConnectConfig, HandshakeError, DEFAULT_BROADCAST_CAPACITY};
use obws::events::{Event as ObwsEvent, OutputState};
use obws::requests::inputs::{InputId, Volume};
use obws::requests::scene_items::{Id as SceneItemLookup, SetEnabled};
use obws::requests::EventSubscription;
use obws::responses::{StatusCode, WebSocketCloseCode};
use tokio::sync::{mpsc, watch};
use tracing::{debug, info, warn};

use crate::config::{Config, KeyAction};
use crate::domain::{
    mul_to_peak_pct, AudioInputState, ObsCommand, ObsConnectionState, ObsEvent, ObsSnapshot,
    ObsStatsSample,
};

/// Parsed OBS WebSocket endpoint.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ObsEndpoint {
    pub host: String,
    pub port: u16,
    pub tls: bool,
}

/// Parse `ws://host:port` (or `wss://host:port`) into host + port.
pub fn parse_obs_ws_url(raw: &str) -> Result<ObsEndpoint> {
    let parsed = url::Url::parse(raw).with_context(|| format!("invalid OBS URL `{raw}`"))?;
    let tls = match parsed.scheme() {
        "ws" => false,
        "wss" => true,
        other => {
            return Err(anyhow!(
                "unsupported OBS URL scheme `{other}` (expected ws://)"
            ))
        }
    };
    let host = parsed
        .host_str()
        .ok_or_else(|| anyhow!("missing host in OBS URL `{raw}`"))?
        .trim_matches(['[', ']'])
        .to_string();
    let port = parsed.port().unwrap_or(4455);
    Ok(ObsEndpoint { host, port, tls })
}

/// Structured output returned by `greycode-obsd inspect`.
#[derive(Clone, Debug)]
pub struct InspectReport {
    pub url: String,
    pub obs_version: String,
    pub ws_version: String,
    pub current_collection: String,
    pub collections: Vec<String>,
    /// Scenes sorted top-to-bottom (matching OBS UI order).
    pub scenes: Vec<String>,
    pub audio_inputs: Vec<AudioInputState>,
}

impl InspectReport {
    /// Format a ready-to-copy YAML summary of collections, scenes, and audio inputs.
    pub fn format_yaml_snippet(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "# Connected to OBS Studio {} (obs-websocket {}) at {}\n",
            self.obs_version, self.ws_version, self.url
        ));
        out.push_str(&format!(
            "# Active Scene Collection: \"{}\"\n",
            self.current_collection
        ));
        out.push_str("# All Scene Collections:\n");
        for c in &self.collections {
            let marker = if c == &self.current_collection {
                " (active)"
            } else {
                ""
            };
            out.push_str(&format!("#   - \"{c}\"{marker}\n"));
        }

        out.push_str("\n# --- Copy-paste into ~/.config/greycode-obs/config.yaml ---\n");
        out.push_str("controls:\n");
        out.push_str("  keys:\n");
        for (i, scene) in self.scenes.iter().take(8).enumerate() {
            let key_num = i + 1;
            let escaped = yaml_escape(scene);
            out.push_str(&format!(
                "    {key_num}:\n      tap: {{ type: \"scene\", scene: \"{escaped}\", label: \"{escaped}\" }}\n"
            ));
        }
        if self.scenes.len() > 8 {
            out.push_str("# Additional scenes beyond 8:\n");
            for scene in &self.scenes[8..] {
                out.push_str(&format!("#   - \"{}\"\n", yaml_escape(scene)));
            }
        }

        out.push_str("\naudio:\n");
        out.push_str("  mode: \"auto_discover\"\n");
        out.push_str("  inputs:\n");
        for input in &self.audio_inputs {
            let escaped = yaml_escape(&input.name);
            let alias = short_alias_suggestion(&input.name);
            let db_str = if input.volume_db.is_finite() {
                format!("{:.1} dB", input.volume_db)
            } else {
                "-inf dB".to_string()
            };
            let mute_str = if input.muted { ", muted" } else { "" };
            out.push_str(&format!(
                "    - {{ name: \"{escaped}\", alias: \"{alias}\" }}  # {db_str}{mute_str}\n"
            ));
        }
        if let Some(first) = self.audio_inputs.first() {
            out.push_str(&format!(
                "  default_input: \"{}\"\n",
                yaml_escape(&first.name)
            ));
        }

        if self.collections.len() > 1 {
            out.push_str("\n# Optional per-Scene-Collection overrides:\n# collections:\n");
            for c in &self.collections {
                out.push_str(&format!("#   \"{}\":\n#     keys:\n#       1:\n#         tap: {{ type: \"scene\", scene: \"...\" }}\n", yaml_escape(c)));
            }
        }

        out
    }
}

fn yaml_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

fn short_alias_suggestion(name: &str) -> String {
    let trimmed = name.trim();
    let mut out = String::new();
    for ch in trimmed.chars().take(4) {
        out.push(ch);
    }
    yaml_escape(&out)
}

/// One-shot inspection helper used by `greycode-obsd inspect`.
pub async fn inspect_obs(url: &str, password: Option<&str>) -> Result<InspectReport> {
    let endpoint = parse_obs_ws_url(url)?;
    if endpoint.tls {
        return Err(anyhow!(
            "wss:// TLS connections are not enabled in this build; use ws:// or an SSH tunnel"
        ));
    }

    let client = obws::Client::connect_with_config(ConnectConfig {
        host: endpoint.host.as_str(),
        port: endpoint.port,
        password,
        event_subscriptions: Some(EventSubscription::NONE),
        broadcast_capacity: DEFAULT_BROADCAST_CAPACITY,
        connect_timeout: Duration::from_secs(5),
        dangerous: None,
    })
    .await
    .map_err(|e| anyhow!("failed to connect to OBS at {url}: {e}"))?;

    let version = client.general().version().await?;
    let sc = client.scene_collections().list().await?;
    let scene_list = client.scenes().list().await?;
    let scenes = sort_scenes_top_to_bottom(&scene_list.scenes);
    let audio_inputs = discover_audio_inputs(&client).await;

    Ok(InspectReport {
        url: url.to_string(),
        obs_version: version.obs_studio_version.to_string(),
        ws_version: version.obs_web_socket_version.to_string(),
        current_collection: sc.current,
        collections: sc.collections,
        scenes,
        audio_inputs,
    })
}

/// Sort OBS `GetSceneList` scenes descending by `sceneIndex` so index 0 matches
/// the topmost scene in the OBS Studio UI.
pub fn sort_scenes_top_to_bottom(raw: &[obws::responses::scenes::Scene]) -> Vec<String> {
    let mut items: Vec<(usize, &str)> = raw.iter().map(|s| (s.index, s.id.name.as_str())).collect();
    items.sort_by_key(|a| std::cmp::Reverse(a.0));
    items
        .into_iter()
        .map(|(_, name)| name.to_string())
        .collect()
}

fn sort_event_scenes_top_to_bottom(raw: &[obws::events::Scene]) -> Vec<String> {
    let mut items: Vec<(usize, &str)> = raw.iter().map(|s| (s.index, s.name.as_str())).collect();
    items.sort_by_key(|a| std::cmp::Reverse(a.0));
    items
        .into_iter()
        .map(|(_, name)| name.to_string())
        .collect()
}

fn build_subscriptions(cfg: &Config) -> EventSubscription {
    let mut subs = EventSubscription::GENERAL
        | EventSubscription::CONFIG
        | EventSubscription::SCENES
        | EventSubscription::INPUTS
        | EventSubscription::OUTPUTS
        | EventSubscription::SCENE_ITEMS
        | EventSubscription::UI;
    if cfg.audio.peak_meter {
        subs |= EventSubscription::INPUT_VOLUME_METERS;
    }
    subs
}

/// Spawn the long-lived OBS WebSocket v5 actor with exponential reconnect backoff,
/// 1 Hz stats polling, concurrent audio discovery, and optional throttled peak meters.
pub async fn run_obs_actor(
    mut cfg_rx: watch::Receiver<Arc<Config>>,
    mut cmd_rx: mpsc::Receiver<ObsCommand>,
    ev_tx: mpsc::Sender<ObsEvent>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let mut cfg = cfg_rx.borrow().clone();
    let mut backoff_ms = cfg.obs.reconnect_initial_ms;
    let mut attempt: u64 = 0;

    loop {
        if *shutdown_rx.borrow() {
            break;
        }

        let _ = ev_tx
            .send(ObsEvent::ConnectionState(ObsConnectionState::Connecting))
            .await;

        let endpoint = match parse_obs_ws_url(&cfg.obs.url) {
            Ok(ep) if !ep.tls => ep,
            Ok(_) => {
                warn!(url = %cfg.obs.url, "wss:// is not supported in this build; waiting for config update");
                let _ = ev_tx
                    .send(ObsEvent::ConnectionState(ObsConnectionState::Disconnected))
                    .await;
                if wait_backoff_or_config(cfg.obs.reconnect_max_ms, &mut cfg_rx, &mut shutdown_rx)
                    .await
                {
                    cfg = cfg_rx.borrow().clone();
                }
                continue;
            }
            Err(err) => {
                warn!(?err, "invalid OBS URL");
                let _ = ev_tx
                    .send(ObsEvent::ConnectionState(ObsConnectionState::Disconnected))
                    .await;
                if wait_backoff_or_config(cfg.obs.reconnect_max_ms, &mut cfg_rx, &mut shutdown_rx)
                    .await
                {
                    cfg = cfg_rx.borrow().clone();
                }
                continue;
            }
        };

        let subs = build_subscriptions(&cfg);
        let connect_res = obws::Client::connect_with_config(ConnectConfig {
            host: endpoint.host.as_str(),
            port: endpoint.port,
            password: cfg.obs.password.as_option(),
            event_subscriptions: Some(subs),
            broadcast_capacity: 256,
            connect_timeout: Duration::from_secs(5),
            dangerous: None,
        })
        .await;

        match connect_res {
            Ok(client) => {
                info!(url = %cfg.obs.url, "connected to OBS WebSocket v5");
                backoff_ms = cfg.obs.reconnect_initial_ms;
                attempt = 0;

                let reconnect_reason = run_connected_session(
                    &client,
                    &mut cfg,
                    &mut cfg_rx,
                    &mut cmd_rx,
                    &ev_tx,
                    &mut shutdown_rx,
                )
                .await;

                if *shutdown_rx.borrow() {
                    break;
                }

                let _ = ev_tx
                    .send(ObsEvent::ConnectionState(ObsConnectionState::Disconnected))
                    .await;

                if reconnect_reason == SessionExit::ConfigChanged {
                    backoff_ms = cfg.obs.reconnect_initial_ms;
                    continue;
                }
            }
            Err(err) => {
                let is_auth_fail = is_auth_failure(&err);
                if is_auth_fail {
                    warn!(url = %cfg.obs.url, "OBS WebSocket authentication failed (4009)");
                    let _ = ev_tx
                        .send(ObsEvent::ConnectionState(ObsConnectionState::AuthFailed))
                        .await;
                    backoff_ms = cfg.obs.reconnect_max_ms;
                } else {
                    debug!(url = %cfg.obs.url, ?err, "OBS WebSocket connect failed; retrying");
                    let _ = ev_tx
                        .send(ObsEvent::ConnectionState(ObsConnectionState::Disconnected))
                        .await;
                }

                attempt = attempt.wrapping_add(1);
                let sleep_ms = apply_jitter(backoff_ms, attempt);
                let cfg_changed =
                    wait_backoff_or_config(sleep_ms, &mut cfg_rx, &mut shutdown_rx).await;
                if cfg_changed {
                    cfg = cfg_rx.borrow().clone();
                    backoff_ms = cfg.obs.reconnect_initial_ms;
                } else {
                    backoff_ms = (backoff_ms.saturating_mul(2)).min(cfg.obs.reconnect_max_ms);
                }
            }
        }
    }
}

#[derive(Copy, Clone, Eq, PartialEq)]
enum SessionExit {
    Disconnected,
    ConfigChanged,
    Shutdown,
}

async fn run_connected_session(
    client: &obws::Client,
    cfg: &mut Arc<Config>,
    cfg_rx: &mut watch::Receiver<Arc<Config>>,
    cmd_rx: &mut mpsc::Receiver<ObsCommand>,
    ev_tx: &mpsc::Sender<ObsEvent>,
    shutdown_rx: &mut watch::Receiver<bool>,
) -> SessionExit {
    let mut events = match client.events() {
        Ok(stream) => stream,
        Err(err) => {
            warn!(?err, "failed to subscribe to OBS event stream");
            return SessionExit::Disconnected;
        }
    };

    // Bootstrap full OBS state snapshot
    match fetch_bootstrap_snapshot(client, cfg).await {
        Ok(snap) => {
            let _ = ev_tx.send(ObsEvent::Bootstrap(snap)).await;
        }
        Err(err) => {
            warn!(?err, "OBS bootstrap failed; reconnecting");
            return SessionExit::Disconnected;
        }
    }

    let mut stats_interval = tokio::time::interval(Duration::from_millis(cfg.obs.stats_poll_ms));
    stats_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let mut collection_changing = false;
    let mut streaming_active = false;
    let mut recording_active = false;
    let mut last_peak_emit = Instant::now() - Duration::from_secs(1);

    // Track scene item IDs -> (scene, source) for SceneItemEnableStateChanged updates
    let mut item_id_map: HashMap<(String, i64), String> =
        resolve_configured_source_ids(client, cfg).await;

    loop {
        tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    return SessionExit::Shutdown;
                }
            }
            res = cfg_rx.changed() => {
                if res.is_err() {
                    return SessionExit::Shutdown;
                }
                let next_cfg = cfg_rx.borrow().clone();
                let conn_changed = next_cfg.obs.url != cfg.obs.url
                    || next_cfg.obs.password != cfg.obs.password;
                let peak_changed = next_cfg.audio.peak_meter != cfg.audio.peak_meter;
                let poll_changed = next_cfg.obs.stats_poll_ms != cfg.obs.stats_poll_ms;
                *cfg = next_cfg;

                if conn_changed {
                    info!("OBS connection URL/password changed; reconnecting");
                    return SessionExit::ConfigChanged;
                }
                if peak_changed {
                    let subs = build_subscriptions(cfg);
                    if let Err(err) = client.reidentify(subs).await {
                        warn!(?err, "OBS reidentify failed; reconnecting");
                        return SessionExit::Disconnected;
                    }
                }
                if poll_changed {
                    stats_interval = tokio::time::interval(Duration::from_millis(cfg.obs.stats_poll_ms));
                    stats_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                }
                item_id_map = resolve_configured_source_ids(client, cfg).await;
            }
            maybe_cmd = cmd_rx.recv() => {
                let Some(cmd) = maybe_cmd else {
                    return SessionExit::Shutdown;
                };
                if collection_changing && !matches!(cmd, ObsCommand::RefreshSnapshot) {
                    debug!(?cmd, "deferring OBS command during scene collection change");
                    continue;
                }
                if matches!(cmd, ObsCommand::RefreshSnapshot) {
                    match fetch_bootstrap_snapshot(client, cfg).await {
                        Ok(snap) => {
                            streaming_active = snap.streaming;
                            recording_active = snap.recording;
                            item_id_map = resolve_configured_source_ids(client, cfg).await;
                            let _ = ev_tx.send(ObsEvent::Bootstrap(snap)).await;
                        }
                        Err(err) => {
                            warn!(?err, "failed to refresh OBS snapshot");
                        }
                    }
                    continue;
                }
                if let Err(err) = execute_obs_command(client, cmd, ev_tx).await {
                    warn!(?err, "OBS command failed");
                }
            }
            _ = stats_interval.tick() => {
                if collection_changing {
                    continue;
                }
                if let Ok(stats) = client.general().stats().await {
                    let mut sample = ObsStatsSample {
                        active_fps: stats.active_fps,
                        cpu_pct: stats.cpu_usage,
                        render_skipped_frames: stats.render_skipped_frames,
                        render_total_frames: stats.render_total_frames,
                        output_skipped_frames: stats.output_skipped_frames,
                        output_total_frames: stats.output_total_frames,
                        stream_skipped_frames: None,
                        stream_total_frames: None,
                        stream_secs: None,
                        record_secs: None,
                    };
                    if streaming_active {
                        if let Ok(st) = client.streaming().status().await {
                            streaming_active = st.active;
                            sample.stream_skipped_frames = Some(st.skipped_frames);
                            sample.stream_total_frames = Some(st.total_frames);
                            sample.stream_secs = Some(st.duration.whole_seconds().max(0) as u32);
                        }
                    }
                    if recording_active {
                        if let Ok(rec) = client.recording().status().await {
                            recording_active = rec.active;
                            sample.record_secs = Some(rec.duration.whole_seconds().max(0) as u32);
                        }
                    }
                    let _ = ev_tx.send(ObsEvent::Stats(sample)).await;
                }
            }
            maybe_ev = events.next() => {
                let Some(ev) = maybe_ev else {
                    warn!("OBS event stream ended");
                    return SessionExit::Disconnected;
                };
                match ev {
                    ObwsEvent::ExitStarted
                    | ObwsEvent::ServerStopping
                    | ObwsEvent::ServerStopped => {
                        info!("OBS WebSocket server stopping/exiting");
                        return SessionExit::Disconnected;
                    }
                    ObwsEvent::CurrentSceneCollectionChanging { .. } => {
                        collection_changing = true;
                    }
                    ObwsEvent::CurrentSceneCollectionChanged { name } => {
                        collection_changing = false;
                        let _ = ev_tx.send(ObsEvent::SceneCollectionChanged(name)).await;
                    }
                    ObwsEvent::SceneListChanged { scenes } => {
                        let sorted = sort_event_scenes_top_to_bottom(&scenes);
                        let _ = ev_tx.send(ObsEvent::SceneListChanged(sorted)).await;
                    }
                    ObwsEvent::CurrentProgramSceneChanged { id } => {
                        let _ = ev_tx.send(ObsEvent::ProgramSceneChanged(id.name)).await;
                    }
                    ObwsEvent::CurrentPreviewSceneChanged { id } => {
                        let _ = ev_tx.send(ObsEvent::PreviewSceneChanged(Some(id.name))).await;
                    }
                    ObwsEvent::StudioModeStateChanged { enabled } => {
                        let _ = ev_tx.send(ObsEvent::StudioModeChanged(enabled)).await;
                        if enabled {
                            if let Ok(prev) = client.scenes().current_preview_scene().await {
                                let _ = ev_tx
                                    .send(ObsEvent::PreviewSceneChanged(Some(prev.id.name)))
                                    .await;
                            }
                        }
                    }
                    ObwsEvent::StreamStateChanged { active, state } => {
                        streaming_active = active;
                        let reconnecting = matches!(state, OutputState::Reconnecting);
                        let _ = ev_tx
                            .send(ObsEvent::StreamStateChanged {
                                active,
                                reconnecting,
                            })
                            .await;
                    }
                    ObwsEvent::RecordStateChanged { active, state, .. } => {
                        recording_active = active;
                        let paused = matches!(state, OutputState::Paused);
                        let _ = ev_tx
                            .send(ObsEvent::RecordStateChanged { active, paused })
                            .await;
                    }
                    ObwsEvent::ReplayBufferStateChanged { active, .. } => {
                        let _ = ev_tx
                            .send(ObsEvent::ReplayBufferStateChanged { active })
                            .await;
                    }
                    ObwsEvent::VirtualcamStateChanged { active, .. } => {
                        let _ = ev_tx
                            .send(ObsEvent::VirtualCamStateChanged { active })
                            .await;
                    }
                    ObwsEvent::InputVolumeChanged { id, db, .. } => {
                        let _ = ev_tx
                            .send(ObsEvent::InputVolumeChanged {
                                name: id.name,
                                db: db as f32,
                            })
                            .await;
                    }
                    ObwsEvent::InputMuteStateChanged { id, muted } => {
                        let _ = ev_tx
                            .send(ObsEvent::InputMuteChanged {
                                name: id.name,
                                muted,
                            })
                            .await;
                    }
                    ObwsEvent::InputCreated { .. }
                    | ObwsEvent::InputRemoved { .. }
                    | ObwsEvent::InputNameChanged { .. } => {
                        if !collection_changing {
                            let inputs = discover_audio_inputs(client).await;
                            let _ = ev_tx.send(ObsEvent::AudioInputsUpdated(inputs)).await;
                        }
                    }
                    ObwsEvent::InputVolumeMeters { inputs } => {
                        if !cfg.audio.peak_meter {
                            continue;
                        }
                        let min_interval = Duration::from_millis(
                            (1000 / u64::from(cfg.audio.peak_meter_hz.max(1))).max(33),
                        );
                        if last_peak_emit.elapsed() < min_interval {
                            continue;
                        }
                        last_peak_emit = Instant::now();
                        for meter in inputs {
                            // OBS InputVolumeMeters: each channel is [magnitude, peak, input_peak]
                            let max_peak = meter
                                .levels
                                .iter()
                                .map(|ch| ch[1])
                                .fold(0.0_f32, f32::max);
                            let peak_pct = mul_to_peak_pct(max_peak);
                            let _ = ev_tx
                                .try_send(ObsEvent::InputPeakChanged {
                                    name: meter.name,
                                    peak_pct,
                                });
                        }
                    }
                    ObwsEvent::SceneItemEnableStateChanged {
                        scene,
                        item_id,
                        enabled,
                    } => {
                        if let Some(source) = item_id_map.get(&(scene.name.clone(), item_id as i64))
                        {
                            let _ = ev_tx
                                .send(ObsEvent::SourceVisibilityChanged {
                                    scene: scene.name,
                                    source: source.clone(),
                                    enabled,
                                })
                                .await;
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

async fn fetch_bootstrap_snapshot(client: &obws::Client, cfg: &Config) -> Result<ObsSnapshot> {
    let collection = client
        .scene_collections()
        .current()
        .await
        .unwrap_or_default();
    let scene_list = client.scenes().list().await?;
    let scenes = sort_scenes_top_to_bottom(&scene_list.scenes);
    let program_scene = scene_list.current_program_scene.map(|s| s.name);
    let mut preview_scene = scene_list.current_preview_scene.map(|s| s.name);

    let studio_mode = client.ui().studio_mode_enabled().await.unwrap_or(false);
    if studio_mode && preview_scene.is_none() {
        preview_scene = client
            .scenes()
            .current_preview_scene()
            .await
            .ok()
            .map(|p| p.id.name);
    }

    let (streaming, stream_reconnecting, stream_secs) = match client.streaming().status().await {
        Ok(st) => (
            st.active,
            st.reconnecting,
            st.duration.whole_seconds().max(0) as u32,
        ),
        Err(_) => (false, false, 0),
    };

    let (recording, record_paused, record_secs) = match client.recording().status().await {
        Ok(rec) => (
            rec.active,
            rec.paused,
            rec.duration.whole_seconds().max(0) as u32,
        ),
        Err(_) => (false, false, 0),
    };

    // OBS v5 gotcha: GetReplayBufferStatus returns 501/504/600 when disabled in OBS Settings.
    let (replay_buffer_available, replay_buffer_active) =
        match client.replay_buffer().status().await {
            Ok(active) => (true, active),
            Err(obws::error::Error::Api {
                code:
                    StatusCode::OutputNotRunning
                    | StatusCode::OutputDisabled
                    | StatusCode::ResourceNotFound,
                ..
            }) => (false, false),
            Err(err) => {
                debug!(
                    ?err,
                    "replay buffer status probe failed; marking unavailable"
                );
                (false, false)
            }
        };

    let virtual_cam_active = client.virtual_cam().status().await.unwrap_or(false);
    let audio_inputs = discover_audio_inputs(client).await;
    let source_visibility = fetch_configured_source_visibility(client, cfg).await;

    Ok(ObsSnapshot {
        scene_collection: collection,
        scenes,
        program_scene,
        preview_scene,
        studio_mode,
        streaming,
        stream_reconnecting,
        stream_secs,
        recording,
        record_paused,
        record_secs,
        replay_buffer_available,
        replay_buffer_active,
        virtual_cam_active,
        audio_inputs,
        source_visibility,
    })
}

/// Portable OBS audio input discovery: probes `GetInputList` candidates concurrently
/// with `GetInputVolume` + `GetInputMute`, cleanly ignoring non-audio sources (`600`).
async fn discover_audio_inputs(client: &obws::Client) -> Vec<AudioInputState> {
    let inputs = match client.inputs().list(None).await {
        Ok(list) => list,
        Err(err) => {
            warn!(?err, "GetInputList failed");
            return Vec::new();
        }
    };

    let probes = inputs.into_iter().map(|inp| async move {
        let name = inp.id.name;
        let vol = client.inputs().volume(InputId::Name(&name)).await.ok()?;
        let muted = client
            .inputs()
            .muted(InputId::Name(&name))
            .await
            .unwrap_or(false);
        Some(AudioInputState {
            name,
            volume_db: vol.db,
            muted,
            peak_pct: 0,
        })
    });

    join_all(probes).await.into_iter().flatten().collect()
}

fn collect_configured_toggle_sources(cfg: &Config) -> BTreeSet<(String, String)> {
    let mut pairs = BTreeSet::new();
    let mut visit = |act: &KeyAction| {
        if let KeyAction::ToggleSource { scene, source, .. } = act {
            pairs.insert((scene.clone(), source.clone()));
        }
    };
    visit(&cfg.fn_config.tap_action);
    for b in cfg.controls.keys.values() {
        if let Some(ref a) = b.tap {
            visit(a);
        }
        if let Some(ref a) = b.fn_action {
            visit(a);
        }
    }
    for coll in cfg.collections.values() {
        for b in coll.keys.values() {
            if let Some(ref a) = b.tap {
                visit(a);
            }
            if let Some(ref a) = b.fn_action {
                visit(a);
            }
        }
    }
    pairs
}

async fn resolve_configured_source_ids(
    client: &obws::Client,
    cfg: &Config,
) -> HashMap<(String, i64), String> {
    let pairs = collect_configured_toggle_sources(cfg);
    let mut map = HashMap::new();
    for (scene, source) in pairs {
        if let Ok(item_id) = client
            .scene_items()
            .id(SceneItemLookup {
                scene: scene.as_str().into(),
                source: source.as_str(),
                search_offset: None,
            })
            .await
        {
            map.insert((scene, item_id), source);
        }
    }
    map
}

async fn fetch_configured_source_visibility(
    client: &obws::Client,
    cfg: &Config,
) -> HashMap<(String, String), bool> {
    let pairs = collect_configured_toggle_sources(cfg);
    let mut map = HashMap::new();
    for (scene, source) in pairs {
        if let Ok(item_id) = client
            .scene_items()
            .id(SceneItemLookup {
                scene: scene.as_str().into(),
                source: source.as_str(),
                search_offset: None,
            })
            .await
        {
            if let Ok(enabled) = client
                .scene_items()
                .enabled(scene.as_str().into(), item_id)
                .await
            {
                map.insert((scene, source), enabled);
            }
        }
    }
    map
}

async fn execute_obs_command(
    client: &obws::Client,
    cmd: ObsCommand,
    ev_tx: &mpsc::Sender<ObsEvent>,
) -> Result<()> {
    match cmd {
        ObsCommand::SetProgramScene(scene) => {
            client
                .scenes()
                .set_current_program_scene(scene.as_str())
                .await?;
        }
        ObsCommand::SetPreviewScene(scene) => {
            client
                .scenes()
                .set_current_preview_scene(scene.as_str())
                .await?;
        }
        ObsCommand::TriggerStudioTransition { transition } => {
            if let Some(ref name) = transition {
                client.transitions().set_current(name.as_str()).await?;
            }
            client.transitions().trigger().await?;
        }
        ObsCommand::ToggleStream => {
            client.streaming().toggle().await?;
        }
        ObsCommand::ToggleRecord => {
            client.recording().toggle().await?;
        }
        ObsCommand::ToggleRecordPause => {
            client.recording().toggle_pause().await?;
        }
        ObsCommand::SaveReplayBuffer => match client.replay_buffer().save().await {
            Ok(()) => {
                let _ = ev_tx
                    .send(ObsEvent::Toast(SetToast {
                        level: ToastLevel::Ok,
                        duration_ms: 2000,
                        text: BoundedStr::from_str_lossy("REPLAY SAVED"),
                    }))
                    .await;
            }
            Err(err) => {
                let _ = ev_tx
                    .send(ObsEvent::Toast(SetToast {
                        level: ToastLevel::Warn,
                        duration_ms: 2500,
                        text: BoundedStr::from_str_lossy("REPLAY UNAVAIL"),
                    }))
                    .await;
                return Err(err.into());
            }
        },
        ObsCommand::ToggleReplayBuffer => {
            client.replay_buffer().toggle().await?;
        }
        ObsCommand::SetStudioMode(enabled) => {
            client.ui().set_studio_mode_enabled(enabled).await?;
        }
        ObsCommand::ToggleVirtualCam => {
            client.virtual_cam().toggle().await?;
        }
        ObsCommand::ToggleSource { scene, source } => {
            let item_id = client
                .scene_items()
                .id(SceneItemLookup {
                    scene: scene.as_str().into(),
                    source: source.as_str(),
                    search_offset: None,
                })
                .await?;
            let currently_enabled = client
                .scene_items()
                .enabled(scene.as_str().into(), item_id)
                .await?;
            let next = !currently_enabled;
            client
                .scene_items()
                .set_enabled(SetEnabled {
                    scene: scene.as_str().into(),
                    item_id,
                    enabled: next,
                })
                .await?;
            let _ = ev_tx
                .send(ObsEvent::SourceVisibilityChanged {
                    scene,
                    source,
                    enabled: next,
                })
                .await;
        }
        ObsCommand::SetInputVolumeDb { input, db } => {
            // OBS WebSocket JSON does not accept -Infinity; map <= -100 dB / -inf to Mul(0.0).
            let vol = if !db.is_finite() || db <= -100.0 {
                Volume::Mul(0.0)
            } else {
                Volume::Db(db)
            };
            client
                .inputs()
                .set_volume(InputId::Name(&input), vol)
                .await?;
        }
        ObsCommand::ToggleInputMute { input } => {
            client.inputs().toggle_mute(InputId::Name(&input)).await?;
        }
        ObsCommand::RefreshSnapshot => {}
    }
    Ok(())
}

fn is_auth_failure(err: &obws::error::Error) -> bool {
    if let obws::error::Error::Handshake(HandshakeError::ConnectionClosed(Some(details))) = err {
        let code: u16 = details.code.into();
        return code == u16::from(WebSocketCloseCode::AuthenticationFailed);
    }
    false
}

/// Apply ±20% deterministic jitter without external RNG dependencies.
fn apply_jitter(base_ms: u64, attempt: u64) -> u64 {
    let hash = attempt.wrapping_mul(6364136223846793005).wrapping_add(1);
    let pct = 80 + (hash % 41); // 80%..=120%
    base_ms.saturating_mul(pct) / 100
}

async fn wait_backoff_or_config(
    wait_ms: u64,
    cfg_rx: &mut watch::Receiver<Arc<Config>>,
    shutdown_rx: &mut watch::Receiver<bool>,
) -> bool {
    tokio::select! {
        _ = tokio::time::sleep(Duration::from_millis(wait_ms)) => false,
        res = cfg_rx.changed() => res.is_ok(),
        _ = shutdown_rx.changed() => false,
    }
}
