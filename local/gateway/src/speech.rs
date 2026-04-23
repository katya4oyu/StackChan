use std::time::Duration;

use anyhow::{Context, Result};
use reqwest::{Client, StatusCode};

use crate::{
    audio::{bytes_to_pcm_i16, pcm_i16_to_bytes},
    models::{SpeechRequest, SpeechTranscriptionResponse},
};

#[derive(Clone)]
pub struct SpeechClient {
    client: Client,
    base_url: String,
}

impl SpeechClient {
    pub fn new(base_url: String, timeout_ms: u64) -> Result<Self> {
        let client = Client::builder()
            .timeout(Duration::from_millis(timeout_ms))
            .build()
            .context("failed to build speech http client")?;
        Ok(Self { client, base_url })
    }

    pub async fn transcribe_pcm(
        &self,
        pcm: &[i16],
        sample_rate: u32,
        channels: u8,
    ) -> Result<String> {
        let bytes = pcm_i16_to_bytes(pcm);
        let url = format!(
            "{}/v1/audio/transcriptions?sample_rate={sample_rate}&channels={channels}&format=pcm_s16le",
            self.base_url.trim_end_matches('/')
        );
        let response = self
            .client
            .post(url)
            .header("content-type", "application/octet-stream")
            .body(bytes)
            .send()
            .await
            .context("failed to call speech transcription endpoint")?;

        ensure_success(response.status(), "speech transcription")?;
        let body = response
            .json::<SpeechTranscriptionResponse>()
            .await
            .context("failed to parse speech transcription response")?;
        Ok(body.text)
    }

    pub async fn health(&self) -> Result<()> {
        let url = format!("{}/health", self.base_url.trim_end_matches('/'));
        let response = self
            .client
            .get(url)
            .send()
            .await
            .context("failed to call speech health endpoint")?;
        ensure_success(response.status(), "speech health")?;
        Ok(())
    }

    pub async fn synthesize_pcm(
        &self,
        text: &str,
        sample_rate: u32,
        channels: u8,
    ) -> Result<Vec<i16>> {
        let response = self.start_synthesis(text, sample_rate, channels).await?;
        let bytes = response
            .bytes()
            .await
            .context("failed to read speech synthesis body")?;
        bytes_to_pcm_i16(&bytes)
    }

    pub async fn start_synthesis(
        &self,
        text: &str,
        sample_rate: u32,
        channels: u8,
    ) -> Result<reqwest::Response> {
        let url = format!("{}/v1/audio/speech", self.base_url.trim_end_matches('/'));
        let request = SpeechRequest {
            text,
            sample_rate,
            channels,
            format: "pcm_s16le",
        };
        let response = self
            .client
            .post(url)
            .json(&request)
            .send()
            .await
            .context("failed to call speech synthesis endpoint")?;

        ensure_success(response.status(), "speech synthesis")?;
        Ok(response)
    }
}

fn ensure_success(status: StatusCode, label: &str) -> Result<()> {
    if !status.is_success() {
        anyhow::bail!("{label} endpoint returned {status}");
    }
    Ok(())
}
