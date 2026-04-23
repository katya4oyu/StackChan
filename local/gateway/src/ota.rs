use axum::{
    Json,
    extract::State,
    http::{HeaderMap, HeaderValue, StatusCode},
    response::IntoResponse,
};
use chrono::Local;

use crate::{
    models::{MqttConfig, OtaResponse, ServerTime, WebSocketConfig},
    state::AppState,
};

pub async fn ota(State(state): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    let device_id = header_string(&headers, "Device-Id").unwrap_or_else(|| "unknown-device".into());
    let client_id = header_string(&headers, "Client-Id").unwrap_or_else(|| device_id.clone());

    let mqtt = if state.config.mqtt_enabled {
        Some(MqttConfig {
            endpoint: state.config.mqtt_endpoint.clone(),
            client_id,
            username: state.config.mqtt_username.clone(),
            password: state.config.mqtt_password.clone(),
            keepalive: state.config.mqtt_keepalive_secs,
            publish_topic: state.config.mqtt_topic_for(&device_id),
        })
    } else {
        None
    };

    let response = OtaResponse {
        websocket: Some(WebSocketConfig {
            url: state.config.websocket_url(),
            token: state.config.ws_token.clone(),
            version: 1,
        }),
        mqtt,
        server_time: ServerTime {
            timestamp: chrono::Utc::now().timestamp_millis(),
            timezone_offset: Local::now().offset().local_minus_utc() / 60,
        },
    };

    (StatusCode::OK, Json(response))
}

pub async fn health() -> impl IntoResponse {
    let payload = serde_json::json!({
        "ok": true,
        "service": "stackchan-local-gateway",
    });
    (StatusCode::OK, Json(payload))
}

fn header_string(headers: &HeaderMap<HeaderValue>, key: &str) -> Option<String> {
    headers
        .get(key)
        .and_then(|value| value.to_str().ok())
        .map(ToOwned::to_owned)
}
