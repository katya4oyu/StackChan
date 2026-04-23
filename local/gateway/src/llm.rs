use anyhow::{Context, Result};
use reqwest::Client;
use serde_json::{Value, json};

use crate::models::{ChatCompletionResponse, ToolCall, ToolSchema};

#[derive(Clone)]
pub struct LlmClient {
    client: Client,
    base_url: String,
    api_token: Option<String>,
    model: String,
    system_prompt: String,
}

#[derive(Debug, Clone)]
pub struct CompletionResult {
    pub content: Option<String>,
    pub tool_calls: Vec<ToolCall>,
}

impl LlmClient {
    pub fn new(
        client: Client,
        base_url: String,
        api_token: Option<String>,
        model: String,
        system_prompt: String,
    ) -> Self {
        Self {
            client,
            base_url,
            api_token,
            model,
            system_prompt,
        }
    }

    pub fn system_message(&self) -> Value {
        json!({
            "role": "system",
            "content": self.system_prompt,
        })
    }

    pub async fn health(&self) -> Result<()> {
        let url = format!("{}/models", self.base_url.trim_end_matches('/'));
        let mut request_builder = self.client.get(url);
        if let Some(api_token) = &self.api_token {
            request_builder = request_builder.bearer_auth(api_token);
        }
        let response = request_builder
            .send()
            .await
            .context("failed to call oMLX models endpoint")?;
        if !response.status().is_success() {
            anyhow::bail!("oMLX health returned {}", response.status());
        }
        Ok(())
    }

    pub async fn complete_with_tools(
        &self,
        messages: &[Value],
        tools: &[ToolSchema],
    ) -> Result<CompletionResult> {
        let tool_defs: Vec<Value> = tools
            .iter()
            .map(|tool| {
                json!({
                    "type": "function",
                    "function": {
                        "name": tool.name,
                        "description": tool.description,
                        "parameters": tool.parameters,
                    }
                })
            })
            .collect();

        let request = json!({
            "model": self.model,
            "messages": messages,
            "temperature": 0.7,
            "tools": tool_defs,
        });

        let url = format!("{}/chat/completions", self.base_url.trim_end_matches('/'));
        let mut request_builder = self.client.post(url).json(&request);
        if let Some(api_token) = &self.api_token {
            request_builder = request_builder.bearer_auth(api_token);
        }
        let response = request_builder
            .send()
            .await
            .context("failed to call oMLX chat completions")?;

        if !response.status().is_success() {
            anyhow::bail!("oMLX returned {}", response.status());
        }

        let body = response
            .json::<ChatCompletionResponse>()
            .await
            .context("failed to parse oMLX response")?;
        let message = body
            .choices
            .first()
            .map(|choice| &choice.message)
            .context("oMLX returned no choices")?;

        let tool_calls = message
            .tool_calls
            .iter()
            .map(|tool_call| -> Result<ToolCall> {
                let arguments = if tool_call.function.arguments.trim().is_empty() {
                    json!({})
                } else {
                    serde_json::from_str(&tool_call.function.arguments).with_context(|| {
                        format!(
                            "failed to parse tool call arguments for {}",
                            tool_call.function.name
                        )
                    })?
                };
                Ok(ToolCall {
                    id: tool_call.id.clone(),
                    name: tool_call.function.name.clone(),
                    arguments,
                })
            })
            .collect::<Result<Vec<_>>>()?;

        let content = message
            .content
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(ToOwned::to_owned);

        Ok(CompletionResult {
            content,
            tool_calls,
        })
    }
}
