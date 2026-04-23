use aes::Aes128;
use anyhow::{Context, Result};
use ctr::cipher::{KeyIvInit, StreamCipher};

type Aes128Ctr = ctr::Ctr128BE<Aes128>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UdpAudioPacket {
    pub packet_type: u8,
    pub flags: u8,
    pub payload_len: u16,
    pub ssrc: u32,
    pub timestamp: u32,
    pub sequence: u32,
    pub payload: Vec<u8>,
}

pub fn encode_udp_audio_packet(
    key: &[u8; 16],
    ssrc: u32,
    timestamp: u32,
    sequence: u32,
    opus_payload: &[u8],
) -> Result<Vec<u8>> {
    let mut nonce = [0_u8; 16];
    nonce[0] = 0x01;
    nonce[1] = 0x00;
    nonce[2..4].copy_from_slice(&(opus_payload.len() as u16).to_be_bytes());
    nonce[4..8].copy_from_slice(&ssrc.to_be_bytes());
    nonce[8..12].copy_from_slice(&timestamp.to_be_bytes());
    nonce[12..16].copy_from_slice(&sequence.to_be_bytes());

    let mut cipher = Aes128Ctr::new_from_slices(key, &nonce)
        .context("failed to create aes-ctr cipher for udp encode")?;
    let mut encrypted = opus_payload.to_vec();
    cipher.apply_keystream(&mut encrypted);

    let mut packet = nonce.to_vec();
    packet.extend_from_slice(&encrypted);
    Ok(packet)
}

pub fn decode_udp_audio_packet(key: &[u8; 16], packet: &[u8]) -> Result<UdpAudioPacket> {
    if packet.len() < 16 {
        anyhow::bail!("udp packet too short");
    }

    let packet_type = packet[0];
    let flags = packet[1];
    let payload_len = u16::from_be_bytes([packet[2], packet[3]]);
    let ssrc = u32::from_be_bytes([packet[4], packet[5], packet[6], packet[7]]);
    let timestamp = u32::from_be_bytes([packet[8], packet[9], packet[10], packet[11]]);
    let sequence = u32::from_be_bytes([packet[12], packet[13], packet[14], packet[15]]);

    let encrypted = &packet[16..];
    if encrypted.len() != payload_len as usize {
        anyhow::bail!("udp payload length mismatch");
    }

    let mut nonce = [0_u8; 16];
    nonce.copy_from_slice(&packet[..16]);
    let mut payload = encrypted.to_vec();
    let mut cipher = Aes128Ctr::new_from_slices(key, &nonce)
        .context("failed to create aes-ctr cipher for udp decode")?;
    cipher.apply_keystream(&mut payload);

    Ok(UdpAudioPacket {
        packet_type,
        flags,
        payload_len,
        ssrc,
        timestamp,
        sequence,
        payload,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn udp_crypto_roundtrip() {
        let key = [7_u8; 16];
        let raw = b"opus-payload";
        let encoded = encode_udp_audio_packet(&key, 10, 20, 30, raw).unwrap();
        let decoded = decode_udp_audio_packet(&key, &encoded).unwrap();
        assert_eq!(decoded.payload, raw);
        assert_eq!(decoded.sequence, 30);
    }
}
