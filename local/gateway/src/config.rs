use std::{env, net::SocketAddr};

use anyhow::{Context, Result};

#[derive(Clone, Debug)]
pub struct AppConfig {
    pub http_bind: SocketAddr,
    pub public_host: String,
    pub public_port: u16,
    pub udp_bind: SocketAddr,
    pub ws_token: String,
    pub speech_base_url: String,
    pub speech_timeout_ms: u64,
    pub default_transcript: String,
    pub default_assistant_text: String,
    pub omlx_base_url: String,
    pub omlx_api_token: Option<String>,
    pub omlx_model: String,
    pub omlx_system_prompt: String,
    pub mcp_config_path: Option<String>,
    pub memory_turns: usize,
    pub mcp_timeout_ms: u64,
    pub mqtt_enabled: bool,
    pub mqtt_broker_mode: MqttBrokerMode,
    pub mqtt_endpoint: String,
    pub mqtt_username: Option<String>,
    pub mqtt_password: Option<String>,
    pub mqtt_keepalive_secs: u16,
    pub mqtt_topic_prefix: String,
    pub input_sample_rate: u32,
    pub output_sample_rate: u32,
    pub opus_frame_ms: u32,
    pub stt_partial_interval_ms: u64,
    pub stt_partial_min_frames: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MqttBrokerMode {
    Embedded,
    External,
}

impl AppConfig {
    pub fn from_env() -> Result<Self> {
        Ok(Self {
            http_bind: parse_addr("STACKCHAN_HTTP_BIND", "0.0.0.0:8787")?,
            public_host: string_var("STACKCHAN_PUBLIC_HOST", "127.0.0.1"),
            public_port: parse_var("STACKCHAN_PUBLIC_PORT", 8787_u16)?,
            udp_bind: parse_addr("STACKCHAN_UDP_BIND", "0.0.0.0:8790")?,
            ws_token: string_var("STACKCHAN_WS_TOKEN", "local-dev-token"),
            speech_base_url: string_var("STACKCHAN_SPEECH_BASE_URL", "http://127.0.0.1:8788"),
            speech_timeout_ms: parse_var("STACKCHAN_SPEECH_TIMEOUT_MS", 10_000_u64)?,
            default_transcript: string_var("STACKCHAN_DEFAULT_TRANSCRIPT", "こんにちは"),
            default_assistant_text: string_var(
                "STACKCHAN_DEFAULT_ASSISTANT_TEXT",
                "ローカルAIゲートウェイです。接続を確認しました。",
            ),
            omlx_base_url: string_var("OMLX_BASE_URL", "http://127.0.0.1:8888/v1"),
            omlx_api_token: optional_var("OMLX_API_TOKEN"),
            omlx_model: string_var("OMLX_MODEL", "Qwen/Qwen2.5-3B-Instruct"),
            omlx_system_prompt: string_var(
                "OMLX_SYSTEM_PROMPT",
                "You are StackChan's local assistant. Keep replies short and spoken.",
            ),
            mcp_config_path: optional_var("STACKCHAN_MCP_CONFIG_PATH"),
            memory_turns: parse_var("STACKCHAN_MEMORY_TURNS", 6_usize)?,
            mcp_timeout_ms: parse_var("STACKCHAN_MCP_TIMEOUT_MS", 5_000_u64)?,
            mqtt_enabled: parse_bool("STACKCHAN_MQTT_ENABLED", true),
            mqtt_broker_mode: parse_mqtt_broker_mode("STACKCHAN_MQTT_BROKER_MODE", "embedded")?,
            mqtt_endpoint: string_var("STACKCHAN_MQTT_ENDPOINT", "127.0.0.1:1883"),
            mqtt_username: optional_var("STACKCHAN_MQTT_USERNAME"),
            mqtt_password: optional_var("STACKCHAN_MQTT_PASSWORD"),
            mqtt_keepalive_secs: parse_var("STACKCHAN_MQTT_KEEPALIVE_SECS", 240_u16)?,
            mqtt_topic_prefix: string_var("STACKCHAN_MQTT_TOPIC_PREFIX", "stackchan"),
            input_sample_rate: parse_var("STACKCHAN_INPUT_SAMPLE_RATE", 16_000_u32)?,
            output_sample_rate: parse_var("STACKCHAN_OUTPUT_SAMPLE_RATE", 24_000_u32)?,
            opus_frame_ms: parse_var("STACKCHAN_OPUS_FRAME_MS", 60_u32)?,
            stt_partial_interval_ms: parse_var("STACKCHAN_STT_PARTIAL_INTERVAL_MS", 300_u64)?,
            stt_partial_min_frames: parse_var("STACKCHAN_STT_PARTIAL_MIN_FRAMES", 3_usize)?,
        })
    }

    pub fn websocket_url(&self) -> String {
        format!("ws://{}:{}/ws", self.public_host, self.public_port)
    }

    pub fn mqtt_topic_for(&self, device_id: &str) -> String {
        format!(
            "{}/{}",
            self.mqtt_topic_prefix.trim_end_matches('/'),
            device_id
        )
    }

    pub fn mqtt_topic_filter(&self) -> String {
        format!("{}/+", self.mqtt_topic_prefix.trim_end_matches('/'))
    }

    pub fn udp_host(&self) -> String {
        self.public_host.clone()
    }
}

fn string_var(name: &str, default: &str) -> String {
    env::var(name).unwrap_or_else(|_| default.to_owned())
}

fn optional_var(name: &str) -> Option<String> {
    env::var(name).ok().filter(|v| !v.is_empty())
}

fn parse_var<T>(name: &str, default: T) -> Result<T>
where
    T: std::str::FromStr,
    T::Err: std::error::Error + Send + Sync + 'static,
{
    match env::var(name) {
        Ok(value) => value
            .parse()
            .with_context(|| format!("failed to parse env {name}={value}")),
        Err(_) => Ok(default),
    }
}

fn parse_addr(name: &str, default: &str) -> Result<SocketAddr> {
    let raw = string_var(name, default);
    raw.parse()
        .with_context(|| format!("failed to parse socket address for {name}={raw}"))
}

fn parse_bool(name: &str, default: bool) -> bool {
    match env::var(name) {
        Ok(value) => matches!(value.as_str(), "1" | "true" | "TRUE" | "yes" | "on"),
        Err(_) => default,
    }
}

fn parse_mqtt_broker_mode(name: &str, default: &str) -> Result<MqttBrokerMode> {
    let raw = string_var(name, default);
    match raw.as_str() {
        "embedded" | "EMBEDDED" => Ok(MqttBrokerMode::Embedded),
        "external" | "EXTERNAL" | "mosquitto" | "MOSQUITTO" => Ok(MqttBrokerMode::External),
        _ => anyhow::bail!("failed to parse env {name}={raw}; expected embedded or external"),
    }
}
