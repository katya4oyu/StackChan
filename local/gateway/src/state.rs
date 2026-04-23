use std::{collections::HashMap, net::SocketAddr, sync::Arc, time::Duration};

use anyhow::{Context, Result};
use axum::extract::ws::Message;
use futures_util::StreamExt;
use reqwest::Client;
use serde_json::{Value, json};
use tokio::sync::{RwLock, mpsc, oneshot};
use tracing::{info, warn};
use uuid::Uuid;

use crate::{
    audio::{
        StreamingOpusEncoder, bytes_to_pcm_i16, decode_opus_frames, encode_pcm_to_opus_frames,
    },
    config::AppConfig,
    crypto::UdpAudioPacket,
    llm::LlmClient,
    mcp::ExternalMcpRegistry,
    models::{DeviceTool, ToolCallResult, ToolSchema, ToolSource, UdpServerConfig},
    speech::SpeechClient,
};

const DEVICE_MCP_INITIALIZE_ID: u64 = 1;
const DEVICE_MCP_LIST_TOOLS_ID: u64 = 2;

#[derive(Clone)]
pub struct AppState {
    pub config: AppConfig,
    pub http_client: Client,
    pub speech: SpeechClient,
    pub llm: LlmClient,
    pub mqtt_sessions: Arc<RwLock<HashMap<String, UdpSession>>>,
    pub sessions: Arc<RwLock<HashMap<String, ConversationSession>>>,
    pub external_mcp: ExternalMcpRegistry,
}

impl AppState {
    pub async fn new(config: AppConfig) -> Result<Self> {
        let http_client = Client::builder().build()?;
        let speech = SpeechClient::new(config.speech_base_url.clone(), config.speech_timeout_ms)?;
        let llm = LlmClient::new(
            http_client.clone(),
            config.omlx_base_url.clone(),
            config.omlx_api_token.clone(),
            config.omlx_model.clone(),
            config.omlx_system_prompt.clone(),
        );
        let external_mcp =
            ExternalMcpRegistry::load(&http_client, config.mcp_config_path.as_deref()).await?;

        match speech.health().await {
            Ok(()) => info!(
                base_url = %config.speech_base_url,
                "speech dependency is reachable"
            ),
            Err(error) => warn!(
                base_url = %config.speech_base_url,
                %error,
                "speech dependency probe failed"
            ),
        }

        match llm.health().await {
            Ok(()) => info!(
                base_url = %config.omlx_base_url,
                "oMLX dependency is reachable"
            ),
            Err(error) => warn!(
                base_url = %config.omlx_base_url,
                %error,
                "oMLX dependency probe failed"
            ),
        }

        Ok(Self {
            config,
            http_client,
            speech,
            llm,
            mqtt_sessions: Arc::new(RwLock::new(HashMap::new())),
            sessions: Arc::new(RwLock::new(HashMap::new())),
            external_mcp,
        })
    }

    pub async fn register_session(&self, session_id: &str, device_id: &str) {
        let mut sessions = self.sessions.write().await;
        sessions
            .entry(session_id.to_owned())
            .or_insert_with(|| ConversationSession {
                session_id: session_id.to_owned(),
                device_id: device_id.to_owned(),
                history: Vec::new(),
                device_mcp: DeviceMcpState::default(),
                ws_outbound: None,
            });
    }

    pub async fn attach_ws_outbound(
        &self,
        session_id: &str,
        outbound_tx: mpsc::Sender<Message>,
    ) -> Result<()> {
        let mut sessions = self.sessions.write().await;
        let session = sessions
            .get_mut(session_id)
            .with_context(|| format!("session {session_id} not found"))?;
        session.ws_outbound = Some(outbound_tx);
        Ok(())
    }

    pub async fn remove_session(&self, session_id: &str) {
        self.sessions.write().await.remove(session_id);
    }

    pub async fn start_device_mcp_discovery(&self, session_id: &str) -> Result<Option<Value>> {
        let mut sessions = self.sessions.write().await;
        let Some(session) = sessions.get_mut(session_id) else {
            return Ok(None);
        };
        session.device_mcp.supported = true;
        session.device_mcp.ready = false;
        session.device_mcp.tools.clear();
        Ok(Some(json!({
            "jsonrpc": "2.0",
            "id": DEVICE_MCP_INITIALIZE_ID,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {}
            }
        })))
    }

    pub async fn handle_device_mcp_message(
        &self,
        session_id: &str,
        payload: Value,
    ) -> Result<Vec<Value>> {
        let mut sessions = self.sessions.write().await;
        let Some(session) = sessions.get_mut(session_id) else {
            return Ok(Vec::new());
        };

        if let Some(result) = payload.get("result") {
            let id = payload
                .get("id")
                .and_then(Value::as_u64)
                .unwrap_or_default();
            if id == DEVICE_MCP_INITIALIZE_ID {
                return Ok(vec![json!({
                    "jsonrpc": "2.0",
                    "id": DEVICE_MCP_LIST_TOOLS_ID,
                    "method": "tools/list"
                })]);
            }

            if id == DEVICE_MCP_LIST_TOOLS_ID {
                let tools = result
                    .get("tools")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                for tool in tools {
                    if let Some(name) = tool.get("name").and_then(Value::as_str) {
                        session.device_mcp.tools.insert(
                            name.to_owned(),
                            DeviceTool {
                                name: name.to_owned(),
                                description: tool
                                    .get("description")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default()
                                    .to_owned(),
                                input_schema: tool
                                    .get("inputSchema")
                                    .cloned()
                                    .unwrap_or_else(|| json!({"type": "object"})),
                            },
                        );
                    }
                }

                if let Some(next_cursor) = result
                    .get("nextCursor")
                    .and_then(Value::as_str)
                    .filter(|cursor| !cursor.is_empty())
                {
                    return Ok(vec![json!({
                        "jsonrpc": "2.0",
                        "id": DEVICE_MCP_LIST_TOOLS_ID,
                        "method": "tools/list",
                        "params": { "cursor": next_cursor }
                    })]);
                }

                session.device_mcp.ready = true;
                return Ok(Vec::new());
            }

            if let Some(sender) = session.device_mcp.pending.remove(&id) {
                let _ = sender.send(Ok(result.clone()));
            }
        } else if let Some(error) = payload.get("error") {
            let id = payload
                .get("id")
                .and_then(Value::as_u64)
                .unwrap_or_default();
            if let Some(sender) = session.device_mcp.pending.remove(&id) {
                let _ = sender.send(Err(anyhow::anyhow!("device MCP returned error: {error}")));
            }
        }

        Ok(Vec::new())
    }

    pub async fn call_device_tool<F, Fut>(
        &self,
        session_id: &str,
        tool_name: &str,
        arguments: Value,
        send_message: F,
    ) -> Result<String>
    where
        F: FnOnce(Value) -> Fut,
        Fut: std::future::Future<Output = Result<()>>,
    {
        let receiver = {
            let mut sessions = self.sessions.write().await;
            let session = sessions
                .get_mut(session_id)
                .with_context(|| format!("session {session_id} not found"))?;
            if !session.device_mcp.ready {
                anyhow::bail!("device MCP is not ready");
            }
            if !session.device_mcp.tools.contains_key(tool_name) {
                anyhow::bail!("device MCP tool {tool_name} not found");
            }

            let request_id = session.device_mcp.next_request_id;
            session.device_mcp.next_request_id += 1;
            let (tx, rx) = oneshot::channel();
            session.device_mcp.pending.insert(request_id, tx);
            let payload = json!({
                "jsonrpc": "2.0",
                "id": request_id,
                "method": "tools/call",
                "params": {
                    "name": tool_name,
                    "arguments": arguments,
                }
            });
            (payload, rx)
        };

        send_message(receiver.0).await?;

        let result = tokio::time::timeout(
            Duration::from_millis(self.config.mcp_timeout_ms),
            receiver.1,
        )
        .await
        .context("device MCP tool call timed out")?
        .context("device MCP response channel closed")??;

        parse_tool_result(result)
    }

    pub async fn wait_for_device_mcp_ready(&self, session_id: &str) {
        for _ in 0..10 {
            let ready = self
                .sessions
                .read()
                .await
                .get(session_id)
                .map(|session| session.device_mcp.ready)
                .unwrap_or(false);
            if ready {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    pub async fn current_tools(&self, session_id: &str) -> Vec<ToolSchema> {
        let mut tools = Vec::new();
        if let Some(session) = self.sessions.read().await.get(session_id) {
            for tool in session.device_mcp.tools.values() {
                tools.push(ToolSchema {
                    name: tool.name.clone(),
                    description: tool.description.clone(),
                    parameters: tool.input_schema.clone(),
                    source: ToolSource::Device,
                });
            }
        }

        let external_tools = self.external_mcp.tools().await;
        for tool in external_tools {
            if tools.iter().any(|existing| existing.name == tool.name) {
                continue;
            }
            tools.push(tool);
        }
        tools
    }

    pub async fn device_tools(&self, session_id: &str) -> Vec<DeviceTool> {
        self.sessions
            .read()
            .await
            .get(session_id)
            .map(|session| session.device_mcp.tools.values().cloned().collect())
            .unwrap_or_default()
    }

    pub async fn session_summaries(&self) -> Vec<SessionSummary> {
        self.sessions
            .read()
            .await
            .values()
            .map(|session| SessionSummary {
                session_id: session.session_id.clone(),
                device_id: session.device_id.clone(),
                device_mcp_ready: session.device_mcp.ready,
                history_len: session.history.len(),
            })
            .collect()
    }

    pub async fn session_snapshot(&self, session_id: &str) -> Option<SessionSnapshot> {
        let session = {
            let sessions = self.sessions.read().await;
            let session = sessions.get(session_id)?;
            SessionSnapshot {
                session_id: session.session_id.clone(),
                device_id: session.device_id.clone(),
                device_mcp_supported: session.device_mcp.supported,
                device_mcp_ready: session.device_mcp.ready,
                history: session.history.clone(),
                device_tools: session.device_mcp.tools.values().cloned().collect(),
                external_tools: Vec::new(),
            }
        };
        let external_tools = self.external_mcp.tools().await;
        Some(SessionSnapshot {
            external_tools,
            ..session
        })
    }

    pub async fn call_device_tool_for_session(
        &self,
        session_id: &str,
        tool_name: &str,
        arguments: Value,
    ) -> Result<String> {
        let outbound_tx = self
            .sessions
            .read()
            .await
            .get(session_id)
            .and_then(|session| session.ws_outbound.clone())
            .with_context(|| format!("session {session_id} has no websocket transport"))?;
        let send_session_id = session_id.to_owned();
        self.call_device_tool(session_id, tool_name, arguments, move |payload| {
            let outbound_tx = outbound_tx.clone();
            async move {
                let envelope = json!({
                    "session_id": send_session_id,
                    "type": "mcp",
                    "payload": payload,
                });
                outbound_tx
                    .send(Message::Text(envelope.to_string().into()))
                    .await
                    .context("failed to send device MCP payload over websocket")?;
                Ok(())
            }
        })
        .await
    }

    pub async fn call_named_tool_for_session(
        &self,
        session_id: &str,
        tool_name: &str,
        arguments: Value,
    ) -> Result<ToolInvocationOutcome> {
        let tools = self.current_tools(session_id).await;
        let tool = tools
            .into_iter()
            .find(|candidate| candidate.name == tool_name)
            .with_context(|| format!("tool {tool_name} not found for session {session_id}"))?;

        let content = match &tool.source {
            ToolSource::Device => {
                self.call_device_tool_for_session(session_id, tool_name, arguments.clone())
                    .await?
            }
            ToolSource::External { .. } => {
                self.external_mcp
                    .call_tool(&self.http_client, tool_name, arguments.clone())
                    .await?
            }
        };

        Ok(ToolInvocationOutcome {
            source: tool.source,
            content,
        })
    }

    pub async fn transcribe_turn(&self, opus_frames: &[Vec<u8>]) -> String {
        if opus_frames.is_empty() {
            warn!(
                fallback = "default_transcript",
                reason = "empty_opus_frames",
                "speech transcription fallback"
            );
            return self.config.default_transcript.clone();
        }

        match decode_opus_frames(
            opus_frames,
            self.config.input_sample_rate,
            1,
            self.config.opus_frame_ms,
        ) {
            Ok(pcm) => match self
                .speech
                .transcribe_pcm(&pcm, self.config.input_sample_rate, 1)
                .await
            {
                Ok(transcript) => transcript,
                Err(error) => {
                    warn!(
                        fallback = "default_transcript",
                        reason = "speech_transcription_failed",
                        %error,
                        "speech transcription fallback"
                    );
                    self.config.default_transcript.clone()
                }
            },
            Err(error) => {
                warn!(
                    fallback = "default_transcript",
                    reason = "opus_decode_failed",
                    %error,
                    "speech transcription fallback"
                );
                self.config.default_transcript.clone()
            }
        }
    }

    pub async fn complete_turn_with_tools<F, Fut>(
        &self,
        session_id: &str,
        transcript: &str,
        mut call_device_tool: F,
    ) -> String
    where
        F: FnMut(String, Value) -> Fut,
        Fut: std::future::Future<Output = Result<String>>,
    {
        self.wait_for_device_mcp_ready(session_id).await;

        let mut messages = vec![self.llm.system_message()];
        for turn in self.session_history(session_id).await {
            messages.push(json!({ "role": "user", "content": turn.user }));
            messages.push(json!({ "role": "assistant", "content": turn.assistant }));
        }
        messages.push(json!({ "role": "user", "content": transcript }));

        for _ in 0..4 {
            let tools = self.current_tools(session_id).await;
            let response = match self.llm.complete_with_tools(&messages, &tools).await {
                Ok(response) => response,
                Err(error) => {
                    warn!(
                        %session_id,
                        fallback = "default_assistant_text",
                        reason = "llm_completion_failed",
                        %error,
                        "LLM completion fallback"
                    );
                    return self.config.default_assistant_text.clone();
                }
            };

            if !response.tool_calls.is_empty() {
                let mut tool_results = Vec::new();
                for tool_call in response.tool_calls {
                    let Some(tool) = tools
                        .iter()
                        .find(|candidate| candidate.name == tool_call.name)
                    else {
                        continue;
                    };
                    let content = match &tool.source {
                        ToolSource::Device => {
                            match call_device_tool(
                                tool_call.name.clone(),
                                tool_call.arguments.clone(),
                            )
                            .await
                            {
                                Ok(content) => content,
                                Err(error) => {
                                    warn!(
                                        %session_id,
                                        tool_name = %tool_call.name,
                                        %error,
                                        "device MCP tool call failed"
                                    );
                                    format!("device MCP error: {error}")
                                }
                            }
                        }
                        ToolSource::External { .. } => match self
                            .external_mcp
                            .call_tool(
                                &self.http_client,
                                &tool_call.name,
                                tool_call.arguments.clone(),
                            )
                            .await
                        {
                            Ok(content) => content,
                            Err(error) => {
                                warn!(
                                    %session_id,
                                    tool_name = %tool_call.name,
                                    %error,
                                    "external MCP tool call failed"
                                );
                                format!("external MCP error: {error}")
                            }
                        },
                    };
                    tool_results.push(ToolCallResult {
                        tool_call_id: tool_call.id,
                        name: tool_call.name,
                        content,
                    });
                }

                let assistant_tool_calls: Vec<Value> = tool_results
                    .iter()
                    .map(|result| {
                        json!({
                            "id": result.tool_call_id,
                            "type": "function",
                            "function": {
                                "name": result.name,
                                "arguments": "{}"
                            }
                        })
                    })
                    .collect();
                messages.push(json!({
                    "role": "assistant",
                    "content": Value::Null,
                    "tool_calls": assistant_tool_calls,
                }));
                for result in tool_results {
                    messages.push(json!({
                        "role": "tool",
                        "tool_call_id": result.tool_call_id,
                        "content": result.content,
                    }));
                }
                continue;
            }

            let assistant_text = response
                .content
                .filter(|text| !text.is_empty())
                .unwrap_or_else(|| {
                    warn!(
                        %session_id,
                        fallback = "default_assistant_text",
                        reason = "empty_llm_content",
                        "LLM content fallback"
                    );
                    self.config.default_assistant_text.clone()
                });
            self.push_history(session_id, transcript, &assistant_text)
                .await;
            return assistant_text;
        }

        warn!(
            %session_id,
            fallback = "default_assistant_text",
            reason = "tool_loop_exhausted",
            "LLM completion fallback"
        );
        self.config.default_assistant_text.clone()
    }

    pub fn spawn_assistant_audio_stream(
        &self,
        assistant_text: String,
    ) -> mpsc::Receiver<Result<Vec<u8>>> {
        let state = self.clone();
        let (tx, rx) = mpsc::channel(8);
        tokio::spawn(async move {
            let stream_result = state
                .produce_assistant_audio_stream(assistant_text.clone(), tx.clone())
                .await;
            if let Err(error) = stream_result {
                let _ = tx.send(Err(error)).await;
            }
        });
        rx
    }

    pub async fn synthesize_assistant_pcm(&self, assistant_text: &str) -> Vec<i16> {
        match self
            .speech
            .synthesize_pcm(assistant_text, self.config.output_sample_rate, 1)
            .await
        {
            Ok(pcm) => pcm,
            Err(error) => {
                warn!(
                    fallback = "tone",
                    reason = "speech_synthesis_failed",
                    %error,
                    "speech synthesis fallback"
                );
                fallback_tone(assistant_text, self.config.output_sample_rate)
            }
        }
    }

    async fn produce_assistant_audio_stream(
        &self,
        assistant_text: String,
        tx: mpsc::Sender<Result<Vec<u8>>>,
    ) -> Result<()> {
        match self
            .speech
            .start_synthesis(&assistant_text, self.config.output_sample_rate, 1)
            .await
        {
            Ok(response) => {
                let mut body = response.bytes_stream();
                let mut encoder = StreamingOpusEncoder::new(
                    self.config.output_sample_rate,
                    1,
                    self.config.opus_frame_ms,
                )?;
                let mut pending_bytes = Vec::new();

                while let Some(chunk) = body.next().await {
                    let chunk = chunk.context("failed to read streaming speech chunk")?;
                    pending_bytes.extend_from_slice(&chunk);
                    let aligned_len = pending_bytes.len() - (pending_bytes.len() % 2);
                    if aligned_len == 0 {
                        continue;
                    }

                    let pcm = bytes_to_pcm_i16(&pending_bytes[..aligned_len])?;
                    for frame in encoder.push_pcm(&pcm)? {
                        if tx.send(Ok(frame)).await.is_err() {
                            return Ok(());
                        }
                    }
                    pending_bytes.drain(..aligned_len);
                }

                if !pending_bytes.is_empty() {
                    anyhow::bail!("speech stream ended with misaligned PCM byte count");
                }

                for frame in encoder.finish()? {
                    if tx.send(Ok(frame)).await.is_err() {
                        return Ok(());
                    }
                }

                Ok(())
            }
            Err(error) => {
                warn!(
                    fallback = "tone_stream",
                    reason = "speech_stream_start_failed",
                    %error,
                    "speech stream fallback"
                );
                let fallback_pcm = fallback_tone(&assistant_text, self.config.output_sample_rate);
                for frame in encode_pcm_to_opus_frames(
                    &fallback_pcm,
                    self.config.output_sample_rate,
                    1,
                    self.config.opus_frame_ms,
                )
                .unwrap_or_default()
                {
                    if tx.send(Ok(frame)).await.is_err() {
                        return Ok(());
                    }
                }
                Ok(())
            }
        }
    }

    async fn session_history(&self, session_id: &str) -> Vec<HistoryTurn> {
        self.sessions
            .read()
            .await
            .get(session_id)
            .map(|session| session.history.clone())
            .unwrap_or_default()
    }

    async fn push_history(&self, session_id: &str, user: &str, assistant: &str) {
        let mut sessions = self.sessions.write().await;
        if let Some(session) = sessions.get_mut(session_id) {
            session.history.push(HistoryTurn {
                user: user.to_owned(),
                assistant: assistant.to_owned(),
            });
            if session.history.len() > self.config.memory_turns {
                let overflow = session.history.len() - self.config.memory_turns;
                session.history.drain(0..overflow);
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct HistoryTurn {
    pub user: String,
    pub assistant: String,
}

#[derive(Debug)]
pub struct ConversationSession {
    pub session_id: String,
    pub device_id: String,
    pub history: Vec<HistoryTurn>,
    pub device_mcp: DeviceMcpState,
    pub ws_outbound: Option<mpsc::Sender<Message>>,
}

#[derive(Debug, Default)]
pub struct DeviceMcpState {
    pub supported: bool,
    pub ready: bool,
    pub tools: HashMap<String, DeviceTool>,
    pub pending: HashMap<u64, oneshot::Sender<Result<Value>>>,
    pub next_request_id: u64,
}

#[derive(Debug, Clone)]
pub struct SessionSummary {
    pub session_id: String,
    pub device_id: String,
    pub device_mcp_ready: bool,
    pub history_len: usize,
}

#[derive(Debug, Clone)]
pub struct SessionSnapshot {
    pub session_id: String,
    pub device_id: String,
    pub device_mcp_supported: bool,
    pub device_mcp_ready: bool,
    pub history: Vec<HistoryTurn>,
    pub device_tools: Vec<DeviceTool>,
    pub external_tools: Vec<ToolSchema>,
}

#[derive(Debug, Clone)]
pub struct ToolInvocationOutcome {
    pub source: ToolSource,
    pub content: String,
}

#[derive(Debug, Clone)]
pub struct UdpSession {
    pub device_id: String,
    pub topic: String,
    pub session_id: String,
    pub udp: UdpServerConfig,
    pub key_bytes: [u8; 16],
    pub remote_addr: Option<SocketAddr>,
    pub next_outgoing_sequence: u32,
    pub next_outgoing_timestamp: u32,
    pub ssrc: u32,
    pub incoming_frames: Vec<Vec<u8>>,
}

impl UdpSession {
    pub fn new(device_id: String, topic: String, server: String, port: u16) -> Self {
        let key_bytes: [u8; 16] = rand::random();
        let nonce_bytes: [u8; 16] = rand::random();
        Self {
            device_id,
            topic,
            session_id: Uuid::new_v4().to_string(),
            udp: UdpServerConfig {
                server,
                port,
                key: hex::encode_upper(key_bytes),
                nonce: hex::encode_upper(nonce_bytes),
            },
            key_bytes,
            remote_addr: None,
            next_outgoing_sequence: 0,
            next_outgoing_timestamp: 0,
            ssrc: rand::random::<u32>(),
            incoming_frames: Vec::new(),
        }
    }

    pub fn accept_packet(&mut self, packet: &UdpAudioPacket, remote_addr: SocketAddr) {
        if self.remote_addr.is_none() {
            self.remote_addr = Some(remote_addr);
        }
        self.incoming_frames.push(packet.payload.clone());
    }
}

fn parse_tool_result(result: Value) -> Result<String> {
    let items = result
        .get("content")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for item in items {
        if item.get("type").and_then(Value::as_str) == Some("text") {
            if let Some(text) = item.get("text").and_then(Value::as_str) {
                return Ok(text.to_owned());
            }
        }
    }
    Ok("ok".to_owned())
}

fn fallback_tone(text: &str, sample_rate: u32) -> Vec<i16> {
    let samples = (sample_rate as usize / 4).max(text.chars().count() * 500);
    (0..samples)
        .map(|index| {
            let t = index as f32 / sample_rate as f32;
            let sample = (t * 440.0 * std::f32::consts::TAU).sin() * 0.12;
            (sample * i16::MAX as f32) as i16
        })
        .collect()
}
