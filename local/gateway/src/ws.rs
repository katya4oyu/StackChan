use anyhow::Context;
use axum::{
    extract::{
        ConnectInfo, Query, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::HeaderMap,
    response::IntoResponse,
};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tracing::{error, info, warn};
use uuid::Uuid;

use crate::{
    models::{AudioParams, ClientControlMessage, HelloMessage, TextEvent},
    state::AppState,
};

#[derive(Debug, Default, Deserialize)]
pub struct WebSocketQuery {
    pub device_id: Option<String>,
    pub client_id: Option<String>,
    pub protocol_version: Option<String>,
}

pub async fn websocket_handler(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    Query(query): Query<WebSocketQuery>,
    headers: HeaderMap,
    ConnectInfo(addr): ConnectInfo<std::net::SocketAddr>,
) -> impl IntoResponse {
    let device_id = headers
        .get("Device-Id")
        .and_then(|value| value.to_str().ok())
        .or(query.device_id.as_deref())
        .unwrap_or("unknown-device")
        .to_owned();
    let client_id = headers
        .get("Client-Id")
        .and_then(|value| value.to_str().ok())
        .or(query.client_id.as_deref())
        .unwrap_or("unknown-client")
        .to_owned();
    let protocol_version = headers
        .get("Protocol-Version")
        .and_then(|value| value.to_str().ok())
        .or(query.protocol_version.as_deref())
        .unwrap_or("1")
        .to_owned();

    ws.on_upgrade(move |socket| {
        handle_socket(socket, state, device_id, client_id, protocol_version, addr)
    })
}

async fn handle_socket(
    socket: WebSocket,
    state: AppState,
    device_id: String,
    client_id: String,
    protocol_version: String,
    addr: std::net::SocketAddr,
) {
    info!(%device_id, %client_id, %protocol_version, %addr, "websocket connected");
    let session_id = Uuid::new_v4().to_string();
    state.register_session(&session_id, &device_id).await;

    let (mut sender, mut receiver) = socket.split();
    let (outbound_tx, mut outbound_rx) = mpsc::channel::<Message>(64);
    if let Err(error) = state
        .attach_ws_outbound(&session_id, outbound_tx.clone())
        .await
    {
        warn!(%device_id, %error, "failed to attach websocket outbound sender");
    }
    tokio::spawn(async move {
        while let Some(message) = outbound_rx.recv().await {
            if sender.send(message).await.is_err() {
                break;
            }
        }
    });

    let mut listen_state = ListenState::default();

    while let Some(message) = receiver.next().await {
        match message {
            Ok(Message::Text(text)) => {
                if let Err(error) = handle_text_message(
                    outbound_tx.clone(),
                    state.clone(),
                    session_id.clone(),
                    device_id.clone(),
                    &mut listen_state,
                    text.as_str(),
                )
                .await
                {
                    error!(%device_id, %error, "failed to handle websocket text message");
                    break;
                }
            }
            Ok(Message::Binary(payload)) => {
                if let Some(frames) = listen_state.push_and_snapshot(
                    payload.to_vec(),
                    state.config.stt_partial_interval_ms,
                    state.config.stt_partial_min_frames,
                ) {
                    tokio::spawn(stream_partial_transcript(
                        outbound_tx.clone(),
                        state.clone(),
                        session_id.clone(),
                        frames,
                    ));
                }
            }
            Ok(Message::Close(_)) => break,
            Ok(Message::Ping(bytes)) => {
                let _ = outbound_tx.send(Message::Pong(bytes)).await;
            }
            Ok(Message::Pong(_)) => {}
            Err(error) => {
                error!(%device_id, %error, "websocket receive error");
                break;
            }
        }
    }

    state.remove_session(&session_id).await;
    info!(%device_id, "websocket disconnected");
}

async fn handle_text_message(
    outbound_tx: mpsc::Sender<Message>,
    state: AppState,
    session_id: String,
    device_id: String,
    listen_state: &mut ListenState,
    text: &str,
) -> anyhow::Result<()> {
    let message: ClientControlMessage = serde_json::from_str(text)?;
    match message.kind.as_str() {
        "hello" => {
            info!(%device_id, %session_id, "received hello");
            let response = HelloMessage {
                kind: "hello",
                transport: "websocket",
                session_id: session_id.clone(),
                audio_params: AudioParams {
                    format: "opus",
                    sample_rate: state.config.output_sample_rate,
                    channels: 1,
                    frame_duration: state.config.opus_frame_ms,
                },
            };
            send_json(&outbound_tx, &serde_json::to_value(response)?).await?;

            if message
                .features
                .as_ref()
                .and_then(|features| features.get("mcp"))
                .and_then(Value::as_bool)
                == Some(true)
            {
                if let Some(payload) = state.start_device_mcp_discovery(&session_id).await? {
                    send_device_mcp(&outbound_tx, &session_id, payload).await?;
                }
            }
        }
        "listen" => match message.state.as_deref() {
            Some("start") => {
                listen_state.start();
                info!(%device_id, %session_id, "listen started");
            }
            Some("stop") => {
                let frames = listen_state.finish();
                info!(
                    %device_id,
                    %session_id,
                    opus_frames = frames.len(),
                    "listen stopped"
                );
                tokio::spawn(process_turn(
                    outbound_tx.clone(),
                    state.clone(),
                    session_id.clone(),
                    device_id,
                    frames,
                ));
            }
            _ => {}
        },
        "abort" => {
            listen_state.abort();
            info!(%device_id, %session_id, "listen aborted");
            let payload = json!({
                "session_id": session_id,
                "type": "tts",
                "state": "stop",
            });
            send_json(&outbound_tx, &payload).await?;
        }
        "mcp" => {
            let replies = state
                .handle_device_mcp_message(
                    &session_id,
                    message.payload.unwrap_or_else(|| json!({})),
                )
                .await?;
            for reply in replies {
                send_device_mcp(&outbound_tx, &session_id, reply).await?;
            }
        }
        "goodbye" => {
            let _ = outbound_tx.send(Message::Close(None)).await;
        }
        _ => {}
    }
    Ok(())
}

async fn process_turn(
    outbound_tx: mpsc::Sender<Message>,
    state: AppState,
    session_id: String,
    device_id: String,
    frames: Vec<Vec<u8>>,
) {
    let result: anyhow::Result<()> = async {
        info!(
            %device_id,
            %session_id,
            opus_frames = frames.len(),
            "starting websocket turn"
        );
        let transcript = state.transcribe_turn(&frames).await;
        info!(
            %device_id,
            %session_id,
            transcript = %transcript,
            "transcription completed"
        );
        let assistant_text = state
            .complete_turn_with_tools(&session_id, &transcript, |tool_name, arguments| {
                let outbound_tx = outbound_tx.clone();
                let state = state.clone();
                let session_id = session_id.clone();
                async move {
                    let send_session_id = session_id.clone();
                    state
                        .call_device_tool(
                            &session_id,
                            &tool_name,
                            arguments,
                            |payload| async move {
                                send_device_mcp(&outbound_tx, &send_session_id, payload).await
                            },
                        )
                        .await
                }
            })
            .await;
        info!(
            %device_id,
            %session_id,
            assistant_text = %assistant_text,
            "llm completion completed"
        );

        send_json(
            &outbound_tx,
            &serde_json::to_value(TextEvent {
                session_id: &session_id,
                kind: "stt",
                state: Some("final"),
                text: Some(&transcript),
                emotion: None,
            })?,
        )
        .await?;
        send_json(
            &outbound_tx,
            &serde_json::to_value(TextEvent {
                session_id: &session_id,
                kind: "llm",
                state: None,
                text: Some(&assistant_text),
                emotion: Some("happy"),
            })?,
        )
        .await?;
        send_json(
            &outbound_tx,
            &serde_json::to_value(TextEvent {
                session_id: &session_id,
                kind: "tts",
                state: Some("start"),
                text: None,
                emotion: None,
            })?,
        )
        .await?;
        info!(%device_id, %session_id, "tts streaming started");

        let mut audio_stream = state.spawn_assistant_audio_stream(assistant_text.clone());
        let mut sent_audio_frames = 0_usize;
        while let Some(frame) = audio_stream.recv().await {
            let frame = frame?;
            outbound_tx
                .send(Message::Binary(frame.into()))
                .await
                .context("failed to send TTS audio frame over websocket")?;
            sent_audio_frames += 1;
        }
        send_json(
            &outbound_tx,
            &serde_json::to_value(TextEvent {
                session_id: &session_id,
                kind: "tts",
                state: Some("stop"),
                text: None,
                emotion: None,
            })?,
        )
        .await?;
        info!(
            %device_id,
            %session_id,
            tts_frames = sent_audio_frames,
            "tts streaming completed"
        );

        Ok(())
    }
    .await;

    if let Err(error) = result {
        warn!(%device_id, %error, "websocket turn failed");
    }
}

async fn send_json(outbound_tx: &mpsc::Sender<Message>, value: &Value) -> anyhow::Result<()> {
    outbound_tx
        .send(Message::Text(value.to_string().into()))
        .await
        .context("failed to queue websocket text frame")?;
    Ok(())
}

async fn send_device_mcp(
    outbound_tx: &mpsc::Sender<Message>,
    session_id: &str,
    payload: Value,
) -> anyhow::Result<()> {
    send_json(
        outbound_tx,
        &json!({
            "session_id": session_id,
            "type": "mcp",
            "payload": payload,
        }),
    )
    .await
}

#[derive(Debug, Default)]
struct ListenState {
    active: bool,
    frames: Vec<Vec<u8>>,
    last_partial_at: Option<Instant>,
    last_partial_frame_count: usize,
}

impl ListenState {
    fn start(&mut self) {
        self.active = true;
        self.frames.clear();
        self.last_partial_at = None;
        self.last_partial_frame_count = 0;
    }

    fn finish(&mut self) -> Vec<Vec<u8>> {
        self.active = false;
        self.last_partial_at = None;
        self.last_partial_frame_count = 0;
        std::mem::take(&mut self.frames)
    }

    fn abort(&mut self) {
        self.active = false;
        self.frames.clear();
        self.last_partial_at = None;
        self.last_partial_frame_count = 0;
    }

    fn push_and_snapshot(
        &mut self,
        frame: Vec<u8>,
        interval_ms: u64,
        min_frames: usize,
    ) -> Option<Vec<Vec<u8>>> {
        if !self.active {
            return None;
        }

        self.frames.push(frame);
        if self.frames.len() < min_frames || self.frames.len() == self.last_partial_frame_count {
            return None;
        }

        if let Some(last_partial_at) = self.last_partial_at {
            if last_partial_at.elapsed() < Duration::from_millis(interval_ms) {
                return None;
            }
        }

        self.last_partial_at = Some(Instant::now());
        self.last_partial_frame_count = self.frames.len();
        Some(self.frames.clone())
    }
}

async fn stream_partial_transcript(
    outbound_tx: mpsc::Sender<Message>,
    state: AppState,
    session_id: String,
    frames: Vec<Vec<u8>>,
) {
    let transcript = state.transcribe_turn(&frames).await;
    if transcript.is_empty() {
        return;
    }
    info!(
        %session_id,
        opus_frames = frames.len(),
        transcript = %transcript,
        "partial transcription emitted"
    );

    let payload = match serde_json::to_value(TextEvent {
        session_id: &session_id,
        kind: "stt",
        state: Some("partial"),
        text: Some(&transcript),
        emotion: None,
    }) {
        Ok(payload) => payload,
        Err(error) => {
            warn!(%error, "failed to encode partial stt payload");
            return;
        }
    };

    let _ = send_json(&outbound_tx, &payload).await;
}
