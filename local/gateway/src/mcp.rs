use std::{collections::HashMap, fs, path::Path, sync::Arc};

use anyhow::{Context, Result};
use reqwest::{
    Client,
    header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue},
};
use serde_json::{Value, json};
use tokio::sync::RwLock;

use crate::models::{
    DeviceTool, ExternalMcpConfigFile, ExternalMcpServerConfig, McpCallToolResult,
    McpListToolsResult, ToolSchema, ToolSource,
};

const MCP_PROTOCOL_VERSION: &str = "2025-03-26";

#[derive(Clone, Default)]
pub struct ExternalMcpRegistry {
    inner: Arc<RwLock<ExternalMcpRegistryInner>>,
}

#[derive(Default)]
struct ExternalMcpRegistryInner {
    servers: HashMap<String, ExternalMcpServer>,
    tools: HashMap<String, ToolSchema>,
}

#[derive(Clone)]
struct ExternalMcpServer {
    name: String,
    url: String,
    headers: HeaderMap,
    session_id: Option<String>,
    tools: HashMap<String, DeviceTool>,
}

impl ExternalMcpRegistry {
    pub async fn load(client: &Client, path: Option<&str>) -> Result<Self> {
        let Some(path) = path.filter(|path| !path.is_empty()) else {
            return Ok(Self::default());
        };

        if !Path::new(path).exists() {
            return Ok(Self::default());
        }

        let raw = fs::read_to_string(path)
            .with_context(|| format!("failed to read MCP config file at {path}"))?;
        let file: ExternalMcpConfigFile = serde_json::from_str(&raw)
            .with_context(|| format!("failed to parse MCP config file at {path}"))?;

        let registry = Self::default();
        for (name, config) in file.mcp_servers {
            let server = initialize_external_server(client, name.clone(), config).await?;
            registry.insert_server(server).await;
        }
        Ok(registry)
    }

    pub async fn tools(&self) -> Vec<ToolSchema> {
        self.inner.read().await.tools.values().cloned().collect()
    }

    pub async fn is_empty(&self) -> bool {
        self.inner.read().await.tools.is_empty()
    }

    pub async fn call_tool(
        &self,
        client: &Client,
        tool_name: &str,
        arguments: Value,
    ) -> Result<String> {
        let server = {
            let inner = self.inner.read().await;
            inner
                .servers
                .values()
                .find(|server| server.tools.contains_key(tool_name))
                .cloned()
        }
        .with_context(|| format!("external MCP tool {tool_name} was not found"))?;

        let result = post_mcp_request(
            client,
            &server.url,
            &server.headers,
            server.session_id.as_deref(),
            "tools/call",
            Some(tool_name),
            json!({
                "jsonrpc": "2.0",
                "id": 10,
                "method": "tools/call",
                "params": {
                    "name": tool_name,
                    "arguments": arguments,
                },
            }),
        )
        .await?;
        let body: McpCallToolResult = serde_json::from_value(
            result
                .get("result")
                .cloned()
                .context("MCP tools/call response is missing result")?,
        )
        .context("failed to parse MCP tools/call response")?;

        if body.is_error {
            anyhow::bail!("external MCP tool {tool_name} returned an error");
        }

        let content = body
            .content
            .into_iter()
            .find(|item| item.kind == "text")
            .and_then(|item| item.text)
            .filter(|text| !text.is_empty())
            .unwrap_or_else(|| "ok".to_owned());
        Ok(content)
    }

    async fn insert_server(&self, server: ExternalMcpServer) {
        let mut inner = self.inner.write().await;
        for tool in server.tools.values() {
            inner
                .tools
                .entry(tool.name.clone())
                .or_insert_with(|| ToolSchema {
                    name: tool.name.clone(),
                    description: tool.description.clone(),
                    parameters: tool.input_schema.clone(),
                    source: ToolSource::External {
                        server: server.name.clone(),
                    },
                });
        }
        inner.servers.insert(server.name.clone(), server);
    }
}

async fn initialize_external_server(
    client: &Client,
    name: String,
    config: ExternalMcpServerConfig,
) -> Result<ExternalMcpServer> {
    let headers = build_headers(&config)?;
    let initialize = post_mcp_request(
        client,
        &config.url,
        &headers,
        None,
        "initialize",
        None,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": {
                    "name": "stackchan-local-gateway",
                    "version": "0.1.0"
                }
            }
        }),
    )
    .await?;

    let session_id = initialize
        .get("_session_id")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);

    let _ = post_mcp_request(
        client,
        &config.url,
        &headers,
        session_id.as_deref(),
        "notifications/initialized",
        None,
        json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }),
    )
    .await;

    let mut cursor: Option<String> = None;
    let mut tools = HashMap::new();
    loop {
        let request = if let Some(cursor) = cursor.as_deref() {
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/list",
                "params": { "cursor": cursor }
            })
        } else {
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/list"
            })
        };
        let response = post_mcp_request(
            client,
            &config.url,
            &headers,
            session_id.as_deref(),
            "tools/list",
            None,
            request,
        )
        .await?;
        let result: McpListToolsResult = serde_json::from_value(
            response
                .get("result")
                .cloned()
                .context("MCP tools/list response is missing result")?,
        )
        .context("failed to parse external MCP tools/list response")?;

        for tool in result.tools {
            tools.insert(
                tool.name.clone(),
                DeviceTool {
                    name: tool.name,
                    description: tool.description,
                    input_schema: tool.input_schema,
                },
            );
        }

        match result.next_cursor.filter(|cursor| !cursor.is_empty()) {
            Some(next_cursor) => cursor = Some(next_cursor),
            None => break,
        }
    }

    Ok(ExternalMcpServer {
        name,
        url: config.url,
        headers,
        session_id,
        tools,
    })
}

fn build_headers(config: &ExternalMcpServerConfig) -> Result<HeaderMap> {
    let mut headers = HeaderMap::new();
    headers.insert(
        ACCEPT,
        HeaderValue::from_static("application/json, text/event-stream"),
    );
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));

    for (name, value) in &config.headers {
        let header_name = HeaderName::from_bytes(name.as_bytes())
            .with_context(|| format!("invalid header name {name}"))?;
        let header_value = HeaderValue::from_str(value)
            .with_context(|| format!("invalid header value for {name}"))?;
        headers.insert(header_name, header_value);
    }

    if let Some(token) = &config.token {
        if !headers.contains_key(AUTHORIZATION) {
            let value = HeaderValue::from_str(&format!("Bearer {token}"))
                .context("invalid bearer token for external MCP")?;
            headers.insert(AUTHORIZATION, value);
        }
    }

    Ok(headers)
}

async fn post_mcp_request(
    client: &Client,
    url: &str,
    headers: &HeaderMap,
    session_id: Option<&str>,
    method: &str,
    name: Option<&str>,
    body: Value,
) -> Result<Value> {
    let mut request = client.post(url).headers(headers.clone());
    request = request.header("Mcp-Method", method);
    if let Some(name) = name {
        request = request.header("Mcp-Name", name);
    }
    if let Some(session_id) = session_id {
        request = request.header("Mcp-Session-Id", session_id);
    }

    let response = request
        .json(&body)
        .send()
        .await
        .with_context(|| format!("failed to send external MCP request to {url}"))?;

    if response.status() == reqwest::StatusCode::ACCEPTED {
        return Ok(json!({}));
    }

    if !response.status().is_success() {
        anyhow::bail!("external MCP server returned {}", response.status());
    }

    let session_id = response
        .headers()
        .get("Mcp-Session-Id")
        .and_then(|value| value.to_str().ok())
        .map(ToOwned::to_owned);
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let text = response
        .text()
        .await
        .context("failed to read external MCP response body")?;
    let mut value = if content_type.contains("text/event-stream") {
        parse_sse_json(&text)?
    } else {
        serde_json::from_str::<Value>(&text)
            .context("failed to parse external MCP JSON response")?
    };

    if let Some(session_id) = session_id {
        if let Some(object) = value.as_object_mut() {
            object.insert("_session_id".to_owned(), Value::String(session_id));
        }
    }
    Ok(value)
}

fn parse_sse_json(text: &str) -> Result<Value> {
    let mut chunks = Vec::new();
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("data:") {
            let trimmed = rest.trim();
            if !trimmed.is_empty() {
                chunks.push(trimmed);
            }
        }
    }

    let payload = chunks.join("\n");
    serde_json::from_str::<Value>(&payload).context("failed to parse SSE JSON payload")
}
