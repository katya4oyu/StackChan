use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;

#[derive(Debug, Serialize)]
pub struct AudioParams {
    pub format: &'static str,
    pub sample_rate: u32,
    pub channels: u8,
    pub frame_duration: u32,
}

#[derive(Debug, Serialize)]
pub struct WebSocketConfig {
    pub url: String,
    pub token: String,
    pub version: u32,
}

#[derive(Debug, Serialize)]
pub struct MqttConfig {
    pub endpoint: String,
    pub client_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    pub keepalive: u16,
    pub publish_topic: String,
}

#[derive(Debug, Serialize)]
pub struct ServerTime {
    pub timestamp: i64,
    pub timezone_offset: i32,
}

#[derive(Debug, Serialize)]
pub struct OtaResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub websocket: Option<WebSocketConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mqtt: Option<MqttConfig>,
    pub server_time: ServerTime,
}

#[derive(Debug, Serialize)]
pub struct HelloMessage {
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub transport: &'static str,
    pub session_id: String,
    pub audio_params: AudioParams,
}

#[derive(Debug, Serialize)]
pub struct TextEvent<'a> {
    pub session_id: &'a str,
    #[serde(rename = "type")]
    pub kind: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub emotion: Option<&'a str>,
}

#[derive(Debug, Deserialize)]
pub struct SpeechTranscriptionResponse {
    pub text: String,
}

#[derive(Debug, Deserialize)]
pub struct ChatCompletionResponse {
    pub choices: Vec<Choice>,
}

#[derive(Debug, Deserialize)]
pub struct Choice {
    pub message: AssistantMessage,
}

#[derive(Debug, Deserialize)]
pub struct AssistantMessage {
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub tool_calls: Vec<OpenAiToolCall>,
}

#[derive(Debug, Deserialize)]
pub struct OpenAiToolCall {
    pub id: String,
    #[serde(default)]
    pub function: OpenAiToolFunction,
}

#[derive(Debug, Deserialize, Default)]
pub struct OpenAiToolFunction {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub arguments: String,
}

#[derive(Debug, Clone)]
pub struct ToolSchema {
    pub name: String,
    pub description: String,
    pub parameters: Value,
    pub source: ToolSource,
}

#[derive(Debug, Clone)]
pub enum ToolSource {
    Device,
    External { server: String },
}

#[derive(Debug, Clone)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

#[derive(Debug, Clone)]
pub struct ToolCallResult {
    pub tool_call_id: String,
    pub name: String,
    pub content: String,
}

#[derive(Debug, Clone)]
pub struct DeviceTool {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

#[derive(Debug, Deserialize)]
pub struct ExternalMcpConfigFile {
    #[serde(rename = "mcpServers", default)]
    pub mcp_servers: HashMap<String, ExternalMcpServerConfig>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct ExternalMcpServerConfig {
    pub url: String,
    #[serde(default)]
    pub headers: HashMap<String, String>,
    #[serde(default)]
    pub token: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct McpListToolsResult {
    #[serde(default)]
    pub tools: Vec<McpToolDefinition>,
    #[serde(rename = "nextCursor", default)]
    pub next_cursor: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct McpToolDefinition {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(rename = "inputSchema", default)]
    pub input_schema: Value,
}

#[derive(Debug, Deserialize)]
pub struct McpCallToolResult {
    #[serde(default)]
    pub content: Vec<McpContentItem>,
    #[serde(rename = "isError", default)]
    pub is_error: bool,
}

#[derive(Debug, Deserialize)]
pub struct McpContentItem {
    #[serde(rename = "type", default)]
    pub kind: String,
    #[serde(default)]
    pub text: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SpeechRequest<'a> {
    pub text: &'a str,
    pub sample_rate: u32,
    pub channels: u8,
    pub format: &'a str,
}

#[derive(Debug, Deserialize)]
pub struct ClientControlMessage {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub features: Option<Value>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub payload: Option<Value>,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct MqttServerHello {
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub source: &'static str,
    pub transport: &'static str,
    pub session_id: String,
    pub audio_params: AudioParams,
    pub udp: UdpServerConfig,
}

#[derive(Debug, Serialize, Clone)]
pub struct UdpServerConfig {
    pub server: String,
    pub port: u16,
    pub key: String,
    pub nonce: String,
}

#[derive(Debug, Serialize)]
pub struct MqttEnvelope {
    pub session_id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub emotion: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
}
