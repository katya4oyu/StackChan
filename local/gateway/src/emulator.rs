use axum::{
    Json,
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderValue, StatusCode, header},
    response::{Html, Response},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    audio::{bytes_to_pcm_i16, decode_opus_frames, encode_pcm_to_opus_frames, pcm_to_wav_bytes},
    models::{DeviceTool, ToolSource},
    state::{AppState, HistoryTurn, SessionSnapshot, SessionSummary},
};

const EMULATOR_HTML: &str = include_str!("../static/emulator.html");
const EMULATOR_CSS: &str = include_str!("../static/emulator.css");
const EMULATOR_JS: &str = include_str!("../static/emulator.js");

pub async fn index() -> Html<&'static str> {
    Html(EMULATOR_HTML)
}

pub async fn stylesheet() -> Response {
    css_response(EMULATOR_CSS)
}

pub async fn script() -> Response {
    js_response(EMULATOR_JS)
}

pub async fn list_sessions(State(state): State<AppState>) -> Json<Vec<SessionSummaryView>> {
    let sessions = state
        .session_summaries()
        .await
        .into_iter()
        .map(SessionSummaryView::from)
        .collect();
    Json(sessions)
}

pub async fn get_session(
    Path(session_id): Path<String>,
    State(state): State<AppState>,
) -> Result<Json<SessionDetailView>, (StatusCode, String)> {
    let Some(snapshot) = state.session_snapshot(&session_id).await else {
        return Err((
            StatusCode::NOT_FOUND,
            format!("session {session_id} was not found"),
        ));
    };
    Ok(Json(SessionDetailView::from(snapshot)))
}

pub async fn call_tool(
    Path(session_id): Path<String>,
    State(state): State<AppState>,
    Json(request): Json<ManualToolCallRequest>,
) -> Result<Json<ManualToolCallResponse>, (StatusCode, String)> {
    let outcome = state
        .call_named_tool_for_session(&session_id, &request.name, request.arguments)
        .await
        .map_err(internal_error)?;

    Ok(Json(ManualToolCallResponse {
        source: source_label(&outcome.source),
        content: outcome.content,
    }))
}

pub async fn text_turn(
    Path(session_id): Path<String>,
    State(state): State<AppState>,
    Json(request): Json<TextTurnRequest>,
) -> Result<Json<TextTurnResponse>, (StatusCode, String)> {
    if state.session_snapshot(&session_id).await.is_none() {
        return Err((
            StatusCode::NOT_FOUND,
            format!("session {session_id} was not found"),
        ));
    }

    let assistant_text = state
        .complete_turn_with_tools(&session_id, &request.text, |tool_name, arguments| {
            let state = state.clone();
            let session_id = session_id.clone();
            async move {
                state
                    .call_device_tool_for_session(&session_id, &tool_name, arguments)
                    .await
            }
        })
        .await;
    let pcm = state.synthesize_assistant_pcm(&assistant_text).await;
    let wav = pcm_to_wav_bytes(&pcm, state.config.output_sample_rate, 1);

    Ok(Json(TextTurnResponse {
        transcript: request.text,
        assistant_text,
        audio_wav_base64: STANDARD.encode(wav),
    }))
}

pub async fn encode_audio(
    Query(query): Query<AudioCodecQuery>,
    body: Bytes,
) -> Result<Json<EncodeAudioResponse>, (StatusCode, String)> {
    let pcm = bytes_to_pcm_i16(&body).map_err(bad_request)?;
    let frames = encode_pcm_to_opus_frames(&pcm, query.sample_rate, query.channels, query.frame_ms)
        .map_err(internal_error)?
        .into_iter()
        .map(|frame| STANDARD.encode(frame))
        .collect();
    Ok(Json(EncodeAudioResponse { frames }))
}

pub async fn decode_audio(
    Json(request): Json<DecodeAudioRequest>,
) -> Result<Response, (StatusCode, String)> {
    let frames = request
        .frames
        .iter()
        .map(|frame| STANDARD.decode(frame).map_err(bad_request))
        .collect::<Result<Vec<_>, _>>()?;
    let pcm = decode_opus_frames(
        &frames,
        request.sample_rate,
        request.channels,
        request.frame_ms,
    )
    .map_err(internal_error)?;
    Ok(wav_response(pcm_to_wav_bytes(
        &pcm,
        request.sample_rate,
        u16::from(request.channels),
    )))
}

fn css_response(body: &'static str) -> Response {
    let mut response = Response::new(body.into());
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/css; charset=utf-8"),
    );
    response
}

fn js_response(body: &'static str) -> Response {
    let mut response = Response::new(body.into());
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/javascript; charset=utf-8"),
    );
    response
}

fn wav_response(body: Vec<u8>) -> Response {
    let mut response = Response::new(body.into());
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static("audio/wav"));
    response
}

fn internal_error(error: anyhow::Error) -> (StatusCode, String) {
    (StatusCode::INTERNAL_SERVER_ERROR, error.to_string())
}

fn bad_request<E: ToString>(error: E) -> (StatusCode, String) {
    (StatusCode::BAD_REQUEST, error.to_string())
}

fn source_label(source: &ToolSource) -> String {
    match source {
        ToolSource::Device => "device".to_owned(),
        ToolSource::External { server } => format!("external:{server}"),
    }
}

#[derive(Debug, Deserialize)]
pub struct ManualToolCallRequest {
    pub name: String,
    #[serde(default)]
    pub arguments: Value,
}

#[derive(Debug, Serialize)]
pub struct ManualToolCallResponse {
    pub source: String,
    pub content: String,
}

#[derive(Debug, Deserialize)]
pub struct TextTurnRequest {
    pub text: String,
}

#[derive(Debug, Serialize)]
pub struct TextTurnResponse {
    pub transcript: String,
    pub assistant_text: String,
    pub audio_wav_base64: String,
}

#[derive(Debug, Deserialize)]
pub struct AudioCodecQuery {
    pub sample_rate: u32,
    pub channels: u8,
    pub frame_ms: u32,
}

#[derive(Debug, Serialize)]
pub struct EncodeAudioResponse {
    pub frames: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct DecodeAudioRequest {
    pub frames: Vec<String>,
    pub sample_rate: u32,
    pub channels: u8,
    pub frame_ms: u32,
}

#[derive(Debug, Serialize)]
pub struct SessionSummaryView {
    pub session_id: String,
    pub device_id: String,
    pub device_mcp_ready: bool,
    pub history_len: usize,
}

impl From<SessionSummary> for SessionSummaryView {
    fn from(value: SessionSummary) -> Self {
        Self {
            session_id: value.session_id,
            device_id: value.device_id,
            device_mcp_ready: value.device_mcp_ready,
            history_len: value.history_len,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct SessionDetailView {
    pub session_id: String,
    pub device_id: String,
    pub device_mcp_supported: bool,
    pub device_mcp_ready: bool,
    pub history: Vec<HistoryTurnView>,
    pub device_tools: Vec<ToolView>,
    pub external_tools: Vec<ToolView>,
}

impl From<SessionSnapshot> for SessionDetailView {
    fn from(value: SessionSnapshot) -> Self {
        Self {
            session_id: value.session_id,
            device_id: value.device_id,
            device_mcp_supported: value.device_mcp_supported,
            device_mcp_ready: value.device_mcp_ready,
            history: value
                .history
                .into_iter()
                .map(HistoryTurnView::from)
                .collect(),
            device_tools: value
                .device_tools
                .into_iter()
                .map(ToolView::from_device)
                .collect(),
            external_tools: value
                .external_tools
                .into_iter()
                .map(ToolView::from_external)
                .collect(),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct HistoryTurnView {
    pub user: String,
    pub assistant: String,
}

impl From<HistoryTurn> for HistoryTurnView {
    fn from(value: HistoryTurn) -> Self {
        Self {
            user: value.user,
            assistant: value.assistant,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct ToolView {
    pub name: String,
    pub description: String,
    pub parameters: Value,
    pub source: String,
}

impl ToolView {
    fn from_device(value: DeviceTool) -> Self {
        Self {
            name: value.name,
            description: value.description,
            parameters: value.input_schema,
            source: "device".to_owned(),
        }
    }

    fn from_external(value: crate::models::ToolSchema) -> Self {
        Self {
            name: value.name,
            description: value.description,
            parameters: value.parameters,
            source: source_label(&value.source),
        }
    }
}
