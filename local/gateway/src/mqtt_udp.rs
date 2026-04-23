use std::{collections::HashMap, net::SocketAddr, sync::Arc, time::Duration};

use anyhow::Result;
use rumqttc::{AsyncClient, Event, EventLoop, Incoming, MqttOptions, QoS};
use serde_json::{Value, json};
use tokio::net::UdpSocket;
use tracing::{error, info, warn};

use crate::{
    broker,
    config::MqttBrokerMode,
    crypto::{decode_udp_audio_packet, encode_udp_audio_packet},
    models::{AudioParams, ClientControlMessage, MqttEnvelope, MqttServerHello},
    state::{AppState, UdpSession},
};

pub async fn start(state: AppState) -> Result<()> {
    if !state.config.mqtt_enabled {
        return Ok(());
    }

    if state.config.mqtt_broker_mode == MqttBrokerMode::Embedded {
        broker::start_embedded(&state.config.mqtt_endpoint).await?;
    }

    let socket = Arc::new(UdpSocket::bind(state.config.udp_bind).await?);
    let udp_port = socket.local_addr()?.port();
    let udp_state = state.clone();
    let udp_socket = Arc::clone(&socket);
    tokio::spawn(async move {
        if let Err(error) = udp_loop(udp_state, udp_socket).await {
            error!(%error, "udp loop terminated");
        }
    });

    let mqtt_state = state.clone();
    tokio::spawn(async move {
        if let Err(error) = mqtt_loop(mqtt_state, udp_port).await {
            error!(%error, "mqtt loop terminated");
        }
    });

    Ok(())
}

async fn mqtt_loop(state: AppState, udp_port: u16) -> Result<()> {
    let (host, port) = split_endpoint(&state.config.mqtt_endpoint);
    let mut options = MqttOptions::new("stackchan-local-gateway", host, port);
    options.set_keep_alive(Duration::from_secs(state.config.mqtt_keepalive_secs.into()));
    if let Some(username) = &state.config.mqtt_username {
        options.set_credentials(
            username,
            state.config.mqtt_password.clone().unwrap_or_default(),
        );
    }

    let (client, mut event_loop): (AsyncClient, EventLoop) = AsyncClient::new(options, 10);
    client
        .subscribe(state.config.mqtt_topic_filter(), QoS::AtMostOnce)
        .await?;
    info!("subscribed to mqtt control topic");

    loop {
        match event_loop.poll().await {
            Ok(Event::Incoming(Incoming::Publish(publish))) => {
                if let Err(error) =
                    handle_mqtt_publish(&state, &client, &publish.topic, &publish.payload, udp_port)
                        .await
                {
                    warn!(%error, topic = %publish.topic, "failed to handle mqtt publish");
                }
            }
            Ok(_) => {}
            Err(error) => {
                warn!(%error, "mqtt event loop error");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }
}

async fn handle_mqtt_publish(
    state: &AppState,
    client: &AsyncClient,
    topic: &str,
    payload: &[u8],
    udp_port: u16,
) -> Result<()> {
    let device_id = topic
        .rsplit('/')
        .next()
        .filter(|segment| !segment.is_empty())
        .unwrap_or("unknown-device")
        .to_owned();
    let message: ClientControlMessage = serde_json::from_slice(payload)?;
    if message.source.as_deref() == Some("server") {
        return Ok(());
    }

    match message.kind.as_str() {
        "hello" if message.payload.is_none() && message.session_id.is_none() => {
            let session = UdpSession::new(
                device_id.clone(),
                topic.to_owned(),
                state.config.udp_host(),
                udp_port,
            );
            state
                .register_session(&session.session_id, &device_id)
                .await;
            let hello = MqttServerHello {
                kind: "hello",
                source: "server",
                transport: "udp",
                session_id: session.session_id.clone(),
                audio_params: AudioParams {
                    format: "opus",
                    sample_rate: state.config.output_sample_rate,
                    channels: 1,
                    frame_duration: state.config.opus_frame_ms,
                },
                udp: session.udp.clone(),
            };
            let session_id = session.session_id.clone();
            state
                .mqtt_sessions
                .write()
                .await
                .insert(device_id.clone(), session);
            client
                .publish(topic, QoS::AtMostOnce, false, serde_json::to_vec(&hello)?)
                .await?;

            if message
                .features
                .as_ref()
                .and_then(|features| features.get("mcp"))
                .and_then(Value::as_bool)
                == Some(true)
            {
                if let Some(payload) = state.start_device_mcp_discovery(&session_id).await? {
                    publish_mqtt_event(
                        client,
                        topic,
                        MqttEnvelope {
                            session_id,
                            kind: "mcp".into(),
                            source: "server".into(),
                            state: None,
                            text: None,
                            emotion: None,
                            payload: Some(payload),
                        },
                    )
                    .await?;
                }
            }
        }
        "listen" => {
            let mut sessions = state.mqtt_sessions.write().await;
            if let Some(session) = sessions.get_mut(&device_id) {
                match message.state.as_deref() {
                    Some("start") => session.incoming_frames.clear(),
                    Some("stop") => {
                        let frames = std::mem::take(&mut session.incoming_frames);
                        let remote_addr = session.remote_addr;
                        let session_id = session.session_id.clone();
                        let topic = session.topic.clone();
                        let key = session.key_bytes;
                        let ssrc = session.ssrc;
                        let sequence = session.next_outgoing_sequence;
                        let timestamp = session.next_outgoing_timestamp;
                        drop(sessions);

                        let state = state.clone();
                        let client = client.clone();
                        tokio::spawn(async move {
                            if let Err(error) = process_turn(
                                state,
                                client,
                                device_id.clone(),
                                topic,
                                session_id,
                                frames,
                                remote_addr,
                                key,
                                ssrc,
                                sequence,
                                timestamp,
                            )
                            .await
                            {
                                warn!(%device_id, %error, "mqtt turn failed");
                            }
                        });
                    }
                    _ => {}
                }
            }
        }
        "mcp" => {
            let session_id = message.session_id.clone().unwrap_or_default();
            let replies = state
                .handle_device_mcp_message(
                    &session_id,
                    message.payload.unwrap_or_else(|| json!({})),
                )
                .await?;
            for reply in replies {
                publish_mqtt_event(
                    client,
                    topic,
                    MqttEnvelope {
                        session_id: session_id.clone(),
                        kind: "mcp".into(),
                        source: "server".into(),
                        state: None,
                        text: None,
                        emotion: None,
                        payload: Some(reply),
                    },
                )
                .await?;
            }
        }
        "goodbye" => {
            let session_id = state
                .mqtt_sessions
                .write()
                .await
                .remove(&device_id)
                .map(|session| session.session_id);
            if let Some(session_id) = session_id {
                state.remove_session(&session_id).await;
            }
        }
        _ => {}
    }

    Ok(())
}

async fn process_turn(
    state: AppState,
    client: AsyncClient,
    device_id: String,
    topic: String,
    session_id: String,
    frames: Vec<Vec<u8>>,
    remote_addr: Option<SocketAddr>,
    key: [u8; 16],
    ssrc: u32,
    sequence: u32,
    timestamp: u32,
) -> Result<()> {
    let transcript = state.transcribe_turn(&frames).await;
    let assistant_text = state
        .complete_turn_with_tools(&session_id, &transcript, |tool_name, arguments| {
            let state = state.clone();
            let client = client.clone();
            let topic = topic.clone();
            let session_id = session_id.clone();
            async move {
                let send_session_id = session_id.clone();
                state
                    .call_device_tool(&session_id, &tool_name, arguments, |payload| async move {
                        publish_mqtt_event(
                            &client,
                            &topic,
                            MqttEnvelope {
                                session_id: send_session_id.clone(),
                                kind: "mcp".into(),
                                source: "server".into(),
                                state: None,
                                text: None,
                                emotion: None,
                                payload: Some(payload),
                            },
                        )
                        .await
                    })
                    .await
            }
        })
        .await;

    publish_mqtt_event(
        &client,
        &topic,
        MqttEnvelope {
            session_id: session_id.clone(),
            kind: "stt".into(),
            source: "server".into(),
            state: None,
            text: Some(transcript),
            emotion: None,
            payload: None,
        },
    )
    .await?;
    publish_mqtt_event(
        &client,
        &topic,
        MqttEnvelope {
            session_id: session_id.clone(),
            kind: "llm".into(),
            source: "server".into(),
            state: None,
            text: Some(assistant_text.clone()),
            emotion: Some("happy".into()),
            payload: None,
        },
    )
    .await?;
    publish_mqtt_event(
        &client,
        &topic,
        MqttEnvelope {
            session_id: session_id.clone(),
            kind: "tts".into(),
            source: "server".into(),
            state: Some("start".into()),
            text: None,
            emotion: None,
            payload: None,
        },
    )
    .await?;

    if let Some(addr) = remote_addr {
        let mut next_seq = sequence;
        let mut next_ts = timestamp;
        let socket = UdpSocket::bind("0.0.0.0:0").await?;
        let mut audio_stream = state.spawn_assistant_audio_stream(assistant_text.clone());
        while let Some(frame) = audio_stream.recv().await {
            let frame = frame?;
            next_seq = next_seq.wrapping_add(1);
            next_ts = next_ts
                .wrapping_add(state.config.output_sample_rate * state.config.opus_frame_ms / 1000);
            let packet = encode_udp_audio_packet(&key, ssrc, next_ts, next_seq, &frame)?;
            socket.send_to(&packet, addr).await?;
        }
        let mut sessions = state.mqtt_sessions.write().await;
        if let Some(session) = sessions.get_mut(&device_id) {
            session.next_outgoing_sequence = next_seq;
            session.next_outgoing_timestamp = next_ts;
        }
    }

    publish_mqtt_event(
        &client,
        &topic,
        MqttEnvelope {
            session_id,
            kind: "tts".into(),
            source: "server".into(),
            state: Some("stop".into()),
            text: None,
            emotion: None,
            payload: None,
        },
    )
    .await?;

    Ok(())
}

async fn publish_mqtt_event(client: &AsyncClient, topic: &str, event: MqttEnvelope) -> Result<()> {
    client
        .publish(topic, QoS::AtMostOnce, false, serde_json::to_vec(&event)?)
        .await?;
    Ok(())
}

async fn udp_loop(state: AppState, socket: Arc<UdpSocket>) -> Result<()> {
    let mut buffer = vec![0_u8; 2048];
    loop {
        let (size, remote_addr) = socket.recv_from(&mut buffer).await?;
        let packet = &buffer[..size];
        let mut sessions = state.mqtt_sessions.write().await;
        let target_key = find_session_key(&mut sessions, remote_addr);
        if let Some(device_id) = target_key {
            if let Some(session) = sessions.get_mut(&device_id) {
                let decoded = decode_udp_audio_packet(&session.key_bytes, packet)?;
                session.accept_packet(&decoded, remote_addr);
            }
        }
    }
}

fn find_session_key(
    sessions: &mut HashMap<String, UdpSession>,
    remote_addr: SocketAddr,
) -> Option<String> {
    if let Some((device_id, _)) = sessions
        .iter()
        .find(|(_, session)| session.remote_addr == Some(remote_addr))
    {
        return Some(device_id.clone());
    }

    sessions
        .iter()
        .find(|(_, session)| session.remote_addr.is_none())
        .map(|(device_id, _)| device_id.clone())
}

fn split_endpoint(endpoint: &str) -> (&str, u16) {
    if let Some((host, port)) = endpoint.rsplit_once(':') {
        if let Ok(port) = port.parse::<u16>() {
            return (host, port);
        }
    }
    (endpoint, 1883)
}
