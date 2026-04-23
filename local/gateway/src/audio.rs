use anyhow::{Context, Result};
use shiguredo_opus::{Application, Decoder, DecoderConfig, Encoder, EncoderConfig, FrameDuration};

pub fn decode_opus_frames(
    frames: &[Vec<u8>],
    sample_rate: u32,
    channels: u8,
    frame_ms: u32,
) -> Result<Vec<i16>> {
    let mut decoder = Decoder::new(decoder_config(sample_rate, channels, frame_ms))?;
    let mut pcm = Vec::new();
    for frame in frames {
        pcm.extend(
            decoder
                .decode(frame)
                .context("failed to decode opus frame")?,
        );
    }
    Ok(pcm)
}

pub fn encode_pcm_to_opus_frames(
    pcm: &[i16],
    sample_rate: u32,
    channels: u8,
    frame_ms: u32,
) -> Result<Vec<Vec<u8>>> {
    let config = encoder_config(sample_rate, channels, frame_ms);
    let mut encoder = Encoder::new(config)?;
    let frame_samples = samples_per_frame(sample_rate, frame_ms) * usize::from(channels);
    let mut result = Vec::new();
    for chunk in pcm.chunks(frame_samples) {
        let mut frame = chunk.to_vec();
        if frame.len() < frame_samples {
            frame.resize(frame_samples, 0);
        }
        result.push(
            encoder
                .encode(&frame)
                .context("failed to encode opus frame")?,
        );
    }
    Ok(result)
}

pub struct StreamingOpusEncoder {
    encoder: Encoder,
    frame_samples: usize,
    pending_pcm: Vec<i16>,
}

impl StreamingOpusEncoder {
    pub fn new(sample_rate: u32, channels: u8, frame_ms: u32) -> Result<Self> {
        let frame_samples = samples_per_frame(sample_rate, frame_ms) * usize::from(channels);
        Ok(Self {
            encoder: Encoder::new(encoder_config(sample_rate, channels, frame_ms))?,
            frame_samples,
            pending_pcm: Vec::new(),
        })
    }

    pub fn push_pcm(&mut self, pcm: &[i16]) -> Result<Vec<Vec<u8>>> {
        self.pending_pcm.extend_from_slice(pcm);
        let mut frames = Vec::new();
        while self.pending_pcm.len() >= self.frame_samples {
            let frame: Vec<i16> = self.pending_pcm.drain(..self.frame_samples).collect();
            frames.push(
                self.encoder
                    .encode(&frame)
                    .context("failed to encode streaming opus frame")?,
            );
        }
        Ok(frames)
    }

    pub fn finish(&mut self) -> Result<Vec<Vec<u8>>> {
        if self.pending_pcm.is_empty() {
            return Ok(Vec::new());
        }

        let mut frame = std::mem::take(&mut self.pending_pcm);
        frame.resize(self.frame_samples, 0);
        Ok(vec![
            self.encoder
                .encode(&frame)
                .context("failed to encode final streaming opus frame")?,
        ])
    }
}

pub fn pcm_i16_to_bytes(pcm: &[i16]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(pcm.len() * 2);
    for sample in pcm {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    bytes
}

pub fn bytes_to_pcm_i16(bytes: &[u8]) -> Result<Vec<i16>> {
    if bytes.len() % 2 != 0 {
        anyhow::bail!("PCM byte stream must be aligned to i16 samples");
    }
    Ok(bytes
        .chunks_exact(2)
        .map(|chunk| i16::from_le_bytes([chunk[0], chunk[1]]))
        .collect())
}

pub fn pcm_to_wav_bytes(pcm: &[i16], sample_rate: u32, channels: u16) -> Vec<u8> {
    let bits_per_sample = 16_u16;
    let block_align = channels * (bits_per_sample / 8);
    let byte_rate = sample_rate * u32::from(block_align);
    let data = pcm_i16_to_bytes(pcm);
    let data_len = data.len() as u32;

    let mut wav = Vec::with_capacity(44 + data.len());
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_len).to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16_u32.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes());
    wav.extend_from_slice(&channels.to_le_bytes());
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    wav.extend_from_slice(&byte_rate.to_le_bytes());
    wav.extend_from_slice(&block_align.to_le_bytes());
    wav.extend_from_slice(&bits_per_sample.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    wav.extend_from_slice(&data);
    wav
}

pub fn samples_per_frame(sample_rate: u32, frame_ms: u32) -> usize {
    (sample_rate as usize * frame_ms as usize) / 1000
}

fn encoder_config(sample_rate: u32, channels: u8, frame_ms: u32) -> EncoderConfig {
    let mut config = EncoderConfig::new(sample_rate, channels);
    config.application = Some(Application::Audio);
    config.frame_duration = Some(frame_duration(frame_ms));
    config.bitrate = Some(32_000);
    config
}

fn decoder_config(sample_rate: u32, channels: u8, frame_ms: u32) -> DecoderConfig {
    let mut config = DecoderConfig::new(sample_rate, channels);
    config.frame_duration = Some(frame_duration(frame_ms));
    config
}

fn frame_duration(frame_ms: u32) -> FrameDuration {
    match frame_ms {
        60 => FrameDuration::Ms60,
        _ => FrameDuration::Ms20,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opus_roundtrip_works() {
        let pcm: Vec<i16> = (0..(samples_per_frame(16_000, 60) * 4))
            .map(|n| ((n as f32 / 12.0).sin() * i16::MAX as f32 * 0.2) as i16)
            .collect();
        let encoded = encode_pcm_to_opus_frames(&pcm, 16_000, 1, 60).unwrap();
        let decoded = decode_opus_frames(&encoded, 16_000, 1, 60).unwrap();
        assert!(!decoded.is_empty());
    }

    #[test]
    fn pcm_bytes_roundtrip() {
        let pcm = vec![0_i16, 1, -1, 1024, -2048];
        let bytes = pcm_i16_to_bytes(&pcm);
        let restored = bytes_to_pcm_i16(&bytes).unwrap();
        assert_eq!(pcm, restored);
    }

    #[test]
    fn streaming_encoder_roundtrip() {
        let pcm: Vec<i16> = (0..(samples_per_frame(24_000, 60) * 3 + 137))
            .map(|n| ((n as f32 / 9.0).sin() * i16::MAX as f32 * 0.18) as i16)
            .collect();
        let mut encoder = StreamingOpusEncoder::new(24_000, 1, 60).unwrap();
        let mut encoded = Vec::new();
        encoded.extend(encoder.push_pcm(&pcm[..1200]).unwrap());
        encoded.extend(encoder.push_pcm(&pcm[1200..3800]).unwrap());
        encoded.extend(encoder.push_pcm(&pcm[3800..]).unwrap());
        encoded.extend(encoder.finish().unwrap());
        let decoded = decode_opus_frames(&encoded, 24_000, 1, 60).unwrap();
        assert!(!decoded.is_empty());
    }

    #[test]
    fn wav_header_is_emitted() {
        let wav = pcm_to_wav_bytes(&[0, 1, -1, 512], 24_000, 1);
        assert_eq!(&wav[..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
    }
}
