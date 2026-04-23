pub mod audio;
pub mod broker;
pub mod config;
pub mod crypto;
pub mod emulator;
pub mod llm;
pub mod mcp;
pub mod models;
pub mod mqtt_udp;
pub mod ota;
pub mod speech;
pub mod state;
pub mod ws;

use axum::{
    Router,
    routing::{get, post},
};
use tower_http::trace::TraceLayer;

use crate::state::AppState;

pub fn build_app(state: AppState) -> Router {
    Router::new()
        .route("/", get(emulator::index))
        .route("/emulator", get(emulator::index))
        .route("/emulator.css", get(emulator::stylesheet))
        .route("/emulator.js", get(emulator::script))
        .route("/healthz", get(ota::health))
        .route("/ota", get(ota::ota).post(ota::ota))
        .route("/ws", get(ws::websocket_handler))
        .route("/api/emulator/sessions", get(emulator::list_sessions))
        .route(
            "/api/emulator/sessions/{session_id}",
            get(emulator::get_session),
        )
        .route(
            "/api/emulator/sessions/{session_id}/tools/call",
            post(emulator::call_tool),
        )
        .route(
            "/api/emulator/sessions/{session_id}/text-turn",
            post(emulator::text_turn),
        )
        .route("/api/emulator/audio/encode", post(emulator::encode_audio))
        .route("/api/emulator/audio/decode", post(emulator::decode_audio))
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}
