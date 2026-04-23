use std::{convert::Infallible, time::Duration as StdDuration};
use std::{net::SocketAddr, path::PathBuf};

use axum::{
    Json, Router,
    body::Body,
    extract::Query,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt, stream};
use rumqttc::{AsyncClient, Event, Incoming, MqttOptions, Outgoing, QoS};
use serde::Deserialize;
use serde_json::{Value, json};
use stackchan_local_gateway::{
    audio::{encode_pcm_to_opus_frames, samples_per_frame},
    broker, build_app,
    config::{AppConfig, MqttBrokerMode},
    crypto::{decode_udp_audio_packet, encode_udp_audio_packet},
    mqtt_udp,
    state::AppState,
};
use tokio::{
    net::{TcpListener, UdpSocket},
    time::{Duration, timeout},
};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{client::IntoClientRequest, protocol::Message},
};

#[tokio::test]
async fn ota_returns_local_transport_config() {
    let speech_addr = spawn_mock_speech_server().await;
    let omlx_addr = spawn_mock_omlx_server().await;
    let (gateway_addr, _) = spawn_gateway_server(test_config(speech_addr, omlx_addr, None)).await;

    let client = reqwest::Client::new();
    let response = client
        .get(format!("http://{gateway_addr}/ota"))
        .header("Device-Id", "AA:BB:CC:DD")
        .header("Client-Id", "client-123")
        .send()
        .await
        .unwrap();

    assert!(response.status().is_success());
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["websocket"]["url"], format!("ws://{gateway_addr}/ws"));
    assert_eq!(body["websocket"]["token"], "local-dev-token");
    assert!(body["mqtt"].is_null());
}

#[tokio::test]
async fn websocket_turn_completes_end_to_end() {
    let speech_addr = spawn_mock_speech_server().await;
    let omlx_addr = spawn_mock_omlx_server().await;
    let (gateway_addr, _) = spawn_gateway_server(test_config(speech_addr, omlx_addr, None)).await;

    let mut request = format!("ws://{gateway_addr}/ws")
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("Authorization", "Bearer local-dev-token".parse().unwrap());
    request
        .headers_mut()
        .insert("Protocol-Version", "1".parse().unwrap());
    request
        .headers_mut()
        .insert("Device-Id", "AA:BB:CC:DD".parse().unwrap());
    request
        .headers_mut()
        .insert("Client-Id", "client-123".parse().unwrap());
    let (mut socket, _) = connect_async(request).await.unwrap();

    socket
        .send(Message::Text(
            json!({
                "type": "hello",
                "version": 1,
                "transport": "websocket",
                "audio_params": {
                    "format": "opus",
                    "sample_rate": 16000,
                    "channels": 1,
                    "frame_duration": 60
                }
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();

    let hello = next_json(&mut socket).await;
    assert_eq!(hello["type"], "hello");
    assert_eq!(hello["transport"], "websocket");
    assert_eq!(hello["audio_params"]["sample_rate"], 24000);

    socket
        .send(Message::Text(
            json!({
                "type": "listen",
                "state": "start",
                "mode": "manual"
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
    socket
        .send(Message::Text(
            json!({
                "type": "listen",
                "state": "stop",
                "mode": "manual"
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();

    let stt = next_json(&mut socket).await;
    assert_eq!(stt["type"], "stt");
    assert_eq!(stt["text"], "こんにちは");

    let llm = next_json(&mut socket).await;
    assert_eq!(llm["type"], "llm");
    assert_eq!(llm["text"], "了解しました。ローカルAIで応答しています。");

    let tts_start = next_json(&mut socket).await;
    assert_eq!(tts_start["type"], "tts");
    assert_eq!(tts_start["state"], "start");

    let mut binary_frames = 0;
    let tts_stop = loop {
        match socket.next().await.unwrap().unwrap() {
            Message::Binary(payload) => {
                assert!(!payload.is_empty());
                binary_frames += 1;
            }
            Message::Text(text) => {
                let value: Value = serde_json::from_str(text.as_str()).unwrap();
                if value["type"] == "tts" && value["state"] == "stop" {
                    break value;
                }
            }
            other => panic!("unexpected websocket frame: {other:?}"),
        }
    };

    assert!(binary_frames > 0);
    assert_eq!(tts_stop["type"], "tts");
    assert_eq!(tts_stop["state"], "stop");
}

#[tokio::test]
async fn websocket_streams_partial_stt_before_stop() {
    let speech_addr = spawn_mock_speech_server().await;
    let omlx_addr = spawn_mock_omlx_server().await;
    let (gateway_addr, _) = spawn_gateway_server(test_config(speech_addr, omlx_addr, None)).await;

    let mut request = format!("ws://{gateway_addr}/ws")
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("Protocol-Version", "1".parse().unwrap());
    request
        .headers_mut()
        .insert("Device-Id", "AA:BB:CC:DD".parse().unwrap());
    request
        .headers_mut()
        .insert("Client-Id", "client-123".parse().unwrap());
    let (mut socket, _) = connect_async(request).await.unwrap();

    socket
        .send(Message::Text(
            json!({
                "type": "hello",
                "version": 1,
                "transport": "websocket",
                "audio_params": {
                    "format": "opus",
                    "sample_rate": 16000,
                    "channels": 1,
                    "frame_duration": 60
                }
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
    let _hello = next_json(&mut socket).await;

    socket
        .send(Message::Text(
            json!({
                "type": "listen",
                "state": "start",
                "mode": "manual"
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();

    let pcm: Vec<i16> = (0..(samples_per_frame(16_000, 60) * 4))
        .map(|n| ((n as f32 / 7.0).sin() * i16::MAX as f32 * 0.16) as i16)
        .collect();
    let frames = encode_pcm_to_opus_frames(&pcm, 16_000, 1, 60).unwrap();
    for frame in frames.iter().take(3) {
        socket
            .send(Message::Binary(frame.clone().into()))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    let partial = wait_for_json(&mut socket, |value| {
        value["type"] == "stt" && value["state"] == "partial"
    })
    .await;
    assert_eq!(partial["type"], "stt");
    assert_eq!(partial["state"], "partial");
    assert!(!partial["text"].as_str().unwrap().is_empty());

    socket
        .send(Message::Text(
            json!({
                "type": "listen",
                "state": "stop",
                "mode": "manual"
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();

    let final_stt = wait_for_json(&mut socket, |value| {
        value["type"] == "stt" && value["state"] == "final"
    })
    .await;
    assert_eq!(final_stt["state"], "final");
}

#[tokio::test]
async fn mqtt_udp_turn_completes_end_to_end() {
    let speech_addr = spawn_mock_speech_server().await;
    let omlx_addr = spawn_mock_omlx_server().await;
    let broker_addr = spawn_test_broker().await;
    let mut config = test_config(speech_addr, omlx_addr, None);
    config.mqtt_enabled = true;
    config.mqtt_broker_mode = MqttBrokerMode::External;
    config.mqtt_endpoint = broker_addr.to_string();
    let (gateway_addr, gateway_state) = spawn_gateway_server(config).await;

    let device_id = "AA:BB:CC:DD";
    let topic = format!("stackchan/{device_id}");
    let (client, mut eventloop) = mqtt_client("device-test", &broker_addr);
    client
        .subscribe(topic.clone(), QoS::AtMostOnce)
        .await
        .unwrap();
    wait_for_suback(&mut eventloop).await;

    let ota: Value = reqwest::Client::new()
        .get(format!("http://{gateway_addr}/ota"))
        .header("Device-Id", device_id)
        .header("Client-Id", "client-123")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ota["mqtt"]["publish_topic"], topic);

    client
        .publish(
            topic.clone(),
            QoS::AtMostOnce,
            false,
            json!({
                "type": "hello",
                "version": 3,
                "transport": "udp",
                "audio_params": {
                    "format": "opus",
                    "sample_rate": 16000,
                    "channels": 1,
                    "frame_duration": 60
                }
            })
            .to_string(),
        )
        .await
        .unwrap();

    let hello = wait_for_mqtt_json(&mut eventloop, |value| {
        value["type"] == "hello"
            && value["transport"] == "udp"
            && value.get("session_id").and_then(Value::as_str).is_some()
    })
    .await;
    let session_id = hello["session_id"].as_str().unwrap().to_owned();
    let udp_host = hello["udp"]["server"].as_str().unwrap();
    let udp_port = hello["udp"]["port"].as_u64().unwrap() as u16;
    let key_hex = hello["udp"]["key"].as_str().unwrap();
    let key_vec = hex::decode(key_hex).unwrap();
    let key: [u8; 16] = key_vec.try_into().unwrap();

    client
        .publish(
            topic.clone(),
            QoS::AtMostOnce,
            false,
            json!({
                "session_id": session_id,
                "type": "listen",
                "state": "start",
                "mode": "manual"
            })
            .to_string(),
        )
        .await
        .unwrap();

    let udp_socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let pcm: Vec<i16> = (0..samples_per_frame(16_000, 60))
        .map(|n| ((n as f32 / 10.0).sin() * i16::MAX as f32 * 0.12) as i16)
        .collect();
    let opus_frames = encode_pcm_to_opus_frames(&pcm, 16_000, 1, 60).unwrap();
    let packet = encode_udp_audio_packet(&key, 1, 960, 1, &opus_frames[0]).unwrap();
    udp_socket
        .send_to(&packet, format!("{udp_host}:{udp_port}"))
        .await
        .unwrap();
    timeout(Duration::from_secs(2), async {
        loop {
            let sessions = gateway_state.mqtt_sessions.read().await;
            let connected = sessions
                .get(device_id)
                .and_then(|session| session.remote_addr)
                .is_some();
            drop(sessions);
            if connected {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    client
        .publish(
            topic.clone(),
            QoS::AtMostOnce,
            false,
            json!({
                "session_id": session_id,
                "type": "listen",
                "state": "stop",
                "mode": "manual"
            })
            .to_string(),
        )
        .await
        .unwrap();

    let stt = wait_for_mqtt_json(&mut eventloop, |value| value["type"] == "stt").await;
    assert_eq!(stt["text"], "こんにちは");

    let llm = wait_for_mqtt_json(&mut eventloop, |value| value["type"] == "llm").await;
    assert_eq!(llm["text"], "了解しました。ローカルAIで応答しています。");

    let tts_start = wait_for_mqtt_json(&mut eventloop, |value| {
        value["type"] == "tts" && value["state"] == "start"
    })
    .await;
    assert_eq!(tts_start["state"], "start");

    let mut buffer = [0_u8; 4096];
    let (size, _) = timeout(Duration::from_secs(2), udp_socket.recv_from(&mut buffer))
        .await
        .unwrap()
        .unwrap();
    assert!(size > 16);
    let decoded = decode_udp_audio_packet(&key, &buffer[..size]).unwrap();
    assert!(!decoded.payload.is_empty());

    let tts_stop = wait_for_mqtt_json(&mut eventloop, |value| {
        value["type"] == "tts" && value["state"] == "stop"
    })
    .await;
    assert_eq!(tts_stop["state"], "stop");
}

#[tokio::test]
async fn websocket_device_mcp_tool_call_roundtrip() {
    let speech_addr = spawn_mock_speech_server().await;
    let omlx_addr = spawn_mock_omlx_server().await;
    let (gateway_addr, _) = spawn_gateway_server(test_config(speech_addr, omlx_addr, None)).await;

    let mut request = format!("ws://{gateway_addr}/ws")
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("Authorization", "Bearer local-dev-token".parse().unwrap());
    request
        .headers_mut()
        .insert("Protocol-Version", "1".parse().unwrap());
    request
        .headers_mut()
        .insert("Device-Id", "AA:BB:CC:DD".parse().unwrap());
    request
        .headers_mut()
        .insert("Client-Id", "client-123".parse().unwrap());
    let (mut socket, _) = connect_async(request).await.unwrap();

    socket
        .send(Message::Text(
            json!({
                "type": "hello",
                "version": 1,
                "features": { "mcp": true },
                "transport": "websocket",
                "audio_params": {
                    "format": "opus",
                    "sample_rate": 16000,
                    "channels": 1,
                    "frame_duration": 60
                }
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();

    let _hello = next_json(&mut socket).await;
    let initialize = next_json(&mut socket).await;
    assert_eq!(initialize["type"], "mcp");
    assert_eq!(initialize["payload"]["method"], "initialize");
    let session_id = initialize["session_id"].as_str().unwrap().to_owned();

    socket
        .send(Message::Text(
            json!({
                "session_id": session_id,
                "type": "mcp",
                "payload": {
                    "jsonrpc": "2.0",
                    "id": 1,
                    "result": {
                        "protocolVersion": "2024-11-05",
                        "capabilities": { "tools": {} },
                        "serverInfo": { "name": "StackChan", "version": "1.0.0" }
                    }
                }
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();

    let tools_list = next_json(&mut socket).await;
    assert_eq!(tools_list["payload"]["method"], "tools/list");
    socket
        .send(Message::Text(
            json!({
                "session_id": session_id,
                "type": "mcp",
                "payload": {
                    "jsonrpc": "2.0",
                    "id": 2,
                    "result": {
                        "tools": [{
                            "name": "self.robot.set_led_color",
                            "description": "Set the LED color",
                            "inputSchema": {
                                "type": "object",
                                "properties": {
                                    "color": { "type": "string" }
                                },
                                "required": ["color"]
                            }
                        }]
                    }
                }
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();

    socket
        .send(Message::Text(
            json!({
                "type": "listen",
                "state": "start",
                "mode": "manual"
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
    socket
        .send(Message::Text(
            json!({
                "type": "listen",
                "state": "stop",
                "mode": "manual"
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();

    let tool_call = wait_for_json(&mut socket, |value| {
        value["type"] == "mcp"
            && value["payload"]["method"] == "tools/call"
            && value["payload"]["params"]["name"] == "self.robot.set_led_color"
    })
    .await;
    let tool_call_id = tool_call["payload"]["id"].as_u64().unwrap();

    socket
        .send(Message::Text(
            json!({
                "session_id": session_id,
                "type": "mcp",
                "payload": {
                    "jsonrpc": "2.0",
                    "id": tool_call_id,
                    "result": {
                        "content": [{
                            "type": "text",
                            "text": "LED changed to blue"
                        }],
                        "isError": false
                    }
                }
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();

    let llm = wait_for_json(&mut socket, |value| value["type"] == "llm").await;
    assert_eq!(llm["text"], "LEDを青にしました。");
}

#[tokio::test]
async fn websocket_external_mcp_tool_call_roundtrip() {
    let speech_addr = spawn_mock_speech_server().await;
    let external_addr = spawn_mock_external_mcp_server().await;
    let config_path = write_external_mcp_config(external_addr);
    let omlx_addr = spawn_mock_omlx_server().await;
    let (gateway_addr, _) = spawn_gateway_server(test_config(
        speech_addr,
        omlx_addr,
        Some(config_path.clone()),
    ))
    .await;

    let mut request = format!("ws://{gateway_addr}/ws")
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("Authorization", "Bearer local-dev-token".parse().unwrap());
    request
        .headers_mut()
        .insert("Protocol-Version", "1".parse().unwrap());
    request
        .headers_mut()
        .insert("Device-Id", "AA:BB:CC:DD".parse().unwrap());
    request
        .headers_mut()
        .insert("Client-Id", "client-123".parse().unwrap());
    let (mut socket, _) = connect_async(request).await.unwrap();

    socket
        .send(Message::Text(
            json!({
                "type": "hello",
                "version": 1,
                "transport": "websocket",
                "audio_params": {
                    "format": "opus",
                    "sample_rate": 16000,
                    "channels": 1,
                    "frame_duration": 60
                }
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();

    let _hello = next_json(&mut socket).await;
    socket
        .send(Message::Text(
            json!({
                "type": "listen",
                "state": "start",
                "mode": "manual"
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
    socket
        .send(Message::Text(
            json!({
                "type": "listen",
                "state": "stop",
                "mode": "manual"
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();

    let llm = wait_for_json(&mut socket, |value| value["type"] == "llm").await;
    assert_eq!(llm["text"], "リビングのライトを点けました。");

    let _ = std::fs::remove_file(config_path);
}

#[tokio::test]
async fn emulator_assets_and_browser_ws_query_flow_work() {
    let speech_addr = spawn_mock_speech_server().await;
    let omlx_addr = spawn_mock_omlx_server().await;
    let (gateway_addr, _) = spawn_gateway_server(test_config(speech_addr, omlx_addr, None)).await;

    let client = reqwest::Client::new();
    let html = client
        .get(format!("http://{gateway_addr}/"))
        .send()
        .await
        .unwrap();
    assert!(html.status().is_success());
    assert!(
        html.text()
            .await
            .unwrap()
            .contains("StackChan Local Emulator")
    );

    let js = client
        .get(format!("http://{gateway_addr}/emulator.js"))
        .send()
        .await
        .unwrap();
    assert!(js.status().is_success());
    assert_eq!(
        js.headers()
            .get(axum::http::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok()),
        Some("application/javascript; charset=utf-8")
    );

    let (mut socket, _) = connect_async(format!(
        "ws://{gateway_addr}/ws?device_id=browser-stackchan&client_id=browser-client&protocol_version=1"
    ))
    .await
    .unwrap();

    socket
        .send(Message::Text(
            json!({
                "type": "hello",
                "version": 1,
                "features": { "mcp": true },
                "transport": "websocket",
                "audio_params": {
                    "format": "opus",
                    "sample_rate": 16000,
                    "channels": 1,
                    "frame_duration": 60
                }
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();

    let hello = next_json(&mut socket).await;
    assert_eq!(hello["type"], "hello");
    let initialize = next_json(&mut socket).await;
    assert_eq!(initialize["payload"]["method"], "initialize");
}

#[tokio::test]
async fn emulator_session_api_and_manual_tool_calls_work() {
    let speech_addr = spawn_mock_speech_server().await;
    let external_addr = spawn_mock_external_mcp_server().await;
    let config_path = write_external_mcp_config(external_addr);
    let omlx_addr = spawn_mock_omlx_server().await;
    let (gateway_addr, _) = spawn_gateway_server(test_config(
        speech_addr,
        omlx_addr,
        Some(config_path.clone()),
    ))
    .await;

    let (mut socket, _) = connect_async(format!(
        "ws://{gateway_addr}/ws?device_id=browser-stackchan&client_id=browser-client&protocol_version=1"
    ))
    .await
    .unwrap();

    socket
        .send(Message::Text(
            json!({
                "type": "hello",
                "version": 1,
                "features": { "mcp": true },
                "transport": "websocket",
                "audio_params": {
                    "format": "opus",
                    "sample_rate": 16000,
                    "channels": 1,
                    "frame_duration": 60
                }
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();

    let hello = next_json(&mut socket).await;
    let session_id = hello["session_id"].as_str().unwrap().to_owned();
    let initialize = next_json(&mut socket).await;
    socket
        .send(Message::Text(
            json!({
                "session_id": session_id,
                "type": "mcp",
                "payload": {
                    "jsonrpc": "2.0",
                    "id": initialize["payload"]["id"],
                    "result": {
                        "protocolVersion": "2024-11-05",
                        "capabilities": { "tools": {} },
                        "serverInfo": { "name": "StackChan Browser", "version": "0.1.0" }
                    }
                }
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();

    let tools_list = next_json(&mut socket).await;
    socket
        .send(Message::Text(
            json!({
                "session_id": session_id,
                "type": "mcp",
                "payload": {
                    "jsonrpc": "2.0",
                    "id": tools_list["payload"]["id"],
                    "result": {
                        "tools": [{
                            "name": "self.robot.set_led_color",
                            "description": "Set the LED color",
                            "inputSchema": {
                                "type": "object",
                                "properties": {
                                    "color": { "type": "string" }
                                }
                            }
                        }]
                    }
                }
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();

    tokio::time::sleep(Duration::from_millis(80)).await;

    let client = reqwest::Client::new();
    let detail: Value = client
        .get(format!(
            "http://{gateway_addr}/api/emulator/sessions/{session_id}"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(detail["device_id"], "browser-stackchan");
    assert_eq!(
        detail["device_tools"][0]["name"],
        "self.robot.set_led_color"
    );
    assert_eq!(detail["external_tools"][0]["name"], "ha_turn_on");

    let gateway_addr_for_call = gateway_addr;
    let session_for_call = session_id.clone();
    let call_handle = tokio::spawn(async move {
        reqwest::Client::new()
            .post(format!(
                "http://{gateway_addr_for_call}/api/emulator/sessions/{session_for_call}/tools/call"
            ))
            .json(&json!({
                "name": "self.robot.set_led_color",
                "arguments": { "color": "amber" }
            }))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    });

    let tool_call = wait_for_json(&mut socket, |value| {
        value["type"] == "mcp"
            && value["payload"]["method"] == "tools/call"
            && value["payload"]["params"]["name"] == "self.robot.set_led_color"
    })
    .await;
    let tool_call_id = tool_call["payload"]["id"].as_u64().unwrap();
    socket
        .send(Message::Text(
            json!({
                "session_id": session_id,
                "type": "mcp",
                "payload": {
                    "jsonrpc": "2.0",
                    "id": tool_call_id,
                    "result": {
                        "content": [{
                            "type": "text",
                            "text": "LED changed to amber"
                        }],
                        "isError": false
                    }
                }
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();

    let tool_result = call_handle.await.unwrap();
    assert_eq!(tool_result["source"], "device");
    assert_eq!(tool_result["content"], "LED changed to amber");

    let external_result: Value = client
        .post(format!(
            "http://{gateway_addr}/api/emulator/sessions/{session_id}/tools/call"
        ))
        .json(&json!({
            "name": "ha_turn_on",
            "arguments": { "entity_id": "light.living_room" }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(external_result["source"], "external:Home Assistant");
    assert_eq!(external_result["content"], "light.living_room turned on");

    let encoded: Value = client
        .post(format!(
            "http://{gateway_addr}/api/emulator/audio/encode?sample_rate=16000&channels=1&frame_ms=60"
        ))
        .header(axum::http::header::CONTENT_TYPE, "application/octet-stream")
        .body(vec![0_u8; 1600])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(encoded["frames"].as_array().unwrap().len() >= 1);

    let _ = std::fs::remove_file(config_path);
}

fn test_config(
    speech_addr: SocketAddr,
    omlx_addr: SocketAddr,
    mcp_path: Option<PathBuf>,
) -> AppConfig {
    let gateway_bind: SocketAddr = "127.0.0.1:0".parse().unwrap();
    let udp_bind: SocketAddr = "127.0.0.1:0".parse().unwrap();

    AppConfig {
        http_bind: gateway_bind,
        public_host: "127.0.0.1".into(),
        public_port: 0,
        udp_bind,
        ws_token: "local-dev-token".into(),
        speech_base_url: format!("http://{speech_addr}"),
        speech_timeout_ms: 5_000,
        default_transcript: "こんにちは".into(),
        default_assistant_text: "ローカルAIゲートウェイです。接続を確認しました。".into(),
        omlx_base_url: format!("http://{omlx_addr}/v1"),
        omlx_api_token: None,
        omlx_model: "Qwen/Qwen2.5-3B-Instruct".into(),
        omlx_system_prompt: "You are StackChan's local assistant.".into(),
        mcp_config_path: mcp_path.map(|path| path.display().to_string()),
        memory_turns: 6,
        mcp_timeout_ms: 5_000,
        mqtt_enabled: false,
        mqtt_broker_mode: MqttBrokerMode::Embedded,
        mqtt_endpoint: "127.0.0.1:1883".into(),
        mqtt_username: None,
        mqtt_password: None,
        mqtt_keepalive_secs: 240,
        mqtt_topic_prefix: "stackchan".into(),
        input_sample_rate: 16_000,
        output_sample_rate: 24_000,
        opus_frame_ms: 60,
        stt_partial_interval_ms: 50,
        stt_partial_min_frames: 2,
    }
}

async fn spawn_gateway_server(mut config: AppConfig) -> (SocketAddr, AppState) {
    let listener = TcpListener::bind(config.http_bind).await.unwrap();
    let addr = listener.local_addr().unwrap();
    config.public_port = addr.port();
    config.udp_bind = "127.0.0.1:0".parse().unwrap();
    let state = AppState::new(config).await.unwrap();
    mqtt_udp::start(state.clone()).await.unwrap();
    let app = build_app(state.clone());
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    (addr, state)
}

async fn spawn_test_broker() -> SocketAddr {
    let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let listen = probe.local_addr().unwrap();
    drop(probe);
    broker::start_embedded(&listen.to_string()).await.unwrap();
    listen
}

async fn spawn_mock_speech_server() -> SocketAddr {
    let app = Router::new()
        .route("/health", get(|| async { Json(json!({ "ok": true })) }))
        .route("/v1/audio/transcriptions", post(mock_transcriptions))
        .route("/v1/audio/speech", post(mock_speech));
    spawn_server(app).await
}

async fn spawn_mock_omlx_server() -> SocketAddr {
    let app = Router::new().route("/v1/chat/completions", post(mock_chat_completions));
    spawn_server(app).await
}

async fn spawn_mock_external_mcp_server() -> SocketAddr {
    let app = Router::new().route("/api/mcp", post(mock_external_mcp));
    spawn_server(app).await
}

async fn spawn_server(app: Router) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    addr
}

fn mqtt_client(client_id: &str, broker_addr: &SocketAddr) -> (AsyncClient, rumqttc::EventLoop) {
    let mut options = MqttOptions::new(client_id, broker_addr.ip().to_string(), broker_addr.port());
    options.set_keep_alive(Duration::from_secs(5));
    AsyncClient::new(options, 10)
}

async fn next_json(
    socket: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
) -> Value {
    match socket.next().await.unwrap().unwrap() {
        Message::Text(text) => serde_json::from_str(text.as_str()).unwrap(),
        other => panic!("expected text frame, got {other:?}"),
    }
}

async fn wait_for_json<F>(
    socket: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    predicate: F,
) -> Value
where
    F: Fn(&Value) -> bool,
{
    loop {
        match socket.next().await.unwrap().unwrap() {
            Message::Text(text) => {
                let value: Value = serde_json::from_str(text.as_str()).unwrap();
                if predicate(&value) {
                    return value;
                }
            }
            Message::Binary(_) => {}
            other => panic!("unexpected websocket frame: {other:?}"),
        }
    }
}

async fn wait_for_suback(eventloop: &mut rumqttc::EventLoop) {
    loop {
        match eventloop.poll().await.unwrap() {
            Event::Outgoing(Outgoing::Subscribe(_)) => continue,
            Event::Incoming(Incoming::SubAck(_)) => return,
            _ => {}
        }
    }
}

async fn wait_for_mqtt_json<F>(eventloop: &mut rumqttc::EventLoop, predicate: F) -> Value
where
    F: Fn(&Value) -> bool,
{
    loop {
        match timeout(Duration::from_secs(5), eventloop.poll())
            .await
            .unwrap()
            .unwrap()
        {
            Event::Incoming(Incoming::Publish(publish)) => {
                let value: Value = serde_json::from_slice(&publish.payload).unwrap();
                if predicate(&value) {
                    return value;
                }
            }
            _ => {}
        }
    }
}

#[derive(Deserialize)]
struct SpeechQuery {
    sample_rate: Option<u32>,
    channels: Option<u8>,
    format: Option<String>,
}

async fn mock_transcriptions(
    Query(query): Query<SpeechQuery>,
    body: axum::body::Bytes,
) -> impl IntoResponse {
    assert_eq!(query.sample_rate, Some(16_000));
    assert_eq!(query.channels, Some(1));
    assert_eq!(query.format.as_deref(), Some("pcm_s16le"));
    assert!(!body.is_empty() || body.is_empty());
    (StatusCode::OK, Json(json!({ "text": "こんにちは" })))
}

async fn mock_speech(Json(request): Json<Value>) -> Response {
    assert_eq!(request["format"], "pcm_s16le");
    assert_eq!(request["channels"], 1);
    let sample_rate = request["sample_rate"].as_u64().unwrap_or(24_000) as usize;
    let sample_count = sample_rate / 5;
    let chunk_samples = sample_rate / 20;
    let mut chunks: Vec<Result<Bytes, Infallible>> = Vec::new();
    let mut current = Vec::with_capacity(chunk_samples * 2);
    for index in 0..sample_count {
        let t = index as f32 / sample_rate as f32;
        let sample = (t * 330.0 * std::f32::consts::TAU).sin() * 0.12;
        current.extend_from_slice(&((sample * i16::MAX as f32) as i16).to_le_bytes());
        if current.len() >= chunk_samples * 2 {
            chunks.push(Ok(Bytes::from(std::mem::take(&mut current))));
            current = Vec::with_capacity(chunk_samples * 2);
        }
    }
    if !current.is_empty() {
        chunks.push(Ok(Bytes::from(current)));
    }

    let body_stream = stream::unfold((chunks, 0_usize), |(chunks, index)| async move {
        if index >= chunks.len() {
            None
        } else {
            tokio::time::sleep(StdDuration::from_millis(10)).await;
            Some((chunks[index].clone(), (chunks, index + 1)))
        }
    });

    (
        [(axum::http::header::CONTENT_TYPE, "application/octet-stream")],
        Body::from_stream(body_stream),
    )
        .into_response()
}

async fn mock_chat_completions(Json(request): Json<Value>) -> impl IntoResponse {
    assert_eq!(request["messages"][1]["content"], "こんにちは");
    if let Some(tools) = request["tools"].as_array() {
        if tools
            .iter()
            .any(|tool| tool["function"]["name"] == "self.robot.set_led_color")
            && request["messages"]
                .as_array()
                .unwrap()
                .iter()
                .all(|message| message["role"] != "tool")
        {
            return (
                StatusCode::OK,
                Json(json!({
                    "choices": [{
                        "message": {
                            "content": null,
                            "tool_calls": [{
                                "id": "call_device_1",
                                "function": {
                                    "name": "self.robot.set_led_color",
                                    "arguments": "{\"color\":\"blue\"}"
                                }
                            }]
                        }
                    }]
                })),
            );
        }
        if tools
            .iter()
            .any(|tool| tool["function"]["name"] == "ha_turn_on")
            && request["messages"]
                .as_array()
                .unwrap()
                .iter()
                .all(|message| message["role"] != "tool")
        {
            return (
                StatusCode::OK,
                Json(json!({
                    "choices": [{
                        "message": {
                            "content": null,
                            "tool_calls": [{
                                "id": "call_external_1",
                                "function": {
                                    "name": "ha_turn_on",
                                    "arguments": "{\"entity_id\":\"light.living_room\"}"
                                }
                            }]
                        }
                    }]
                })),
            );
        }
    }

    if request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .any(|message| message["role"] == "tool" && message["content"] == "LED changed to blue")
    {
        return (
            StatusCode::OK,
            Json(json!({
                "choices": [{
                    "message": {
                        "content": "LEDを青にしました。"
                    }
                }]
            })),
        );
    }

    if request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .any(|message| {
            message["role"] == "tool" && message["content"] == "light.living_room turned on"
        })
    {
        return (
            StatusCode::OK,
            Json(json!({
                "choices": [{
                    "message": {
                        "content": "リビングのライトを点けました。"
                    }
                }]
            })),
        );
    }

    (
        StatusCode::OK,
        Json(json!({
            "choices": [{
                "message": {
                    "content": "了解しました。ローカルAIで応答しています。"
                }
            }]
        })),
    )
}

async fn mock_external_mcp(
    headers: axum::http::HeaderMap,
    Json(request): Json<Value>,
) -> impl IntoResponse {
    let method = headers
        .get("Mcp-Method")
        .and_then(|value| value.to_str().ok())
        .unwrap();
    if method == "initialize" {
        return json_response_with_session(
            json!({
                "jsonrpc": "2.0",
                "id": request["id"],
                "result": {
                    "protocolVersion": "2025-03-26",
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": "Home Assistant", "version": "2026.4" }
                }
            }),
            Some("external-session-1"),
        );
    }

    if method == "notifications/initialized" {
        return StatusCode::ACCEPTED.into_response();
    }

    if method == "tools/list" {
        return json_response_with_session(
            json!({
                "jsonrpc": "2.0",
                "id": request["id"],
                "result": {
                    "tools": [{
                        "name": "ha_turn_on",
                        "description": "Turn on a Home Assistant entity",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "entity_id": { "type": "string" }
                            },
                            "required": ["entity_id"]
                        }
                    }]
                }
            }),
            None,
        );
    }

    json_response_with_session(
        json!({
            "jsonrpc": "2.0",
            "id": request["id"],
            "result": {
                "content": [{
                    "type": "text",
                    "text": format!("{} turned on", request["params"]["arguments"]["entity_id"].as_str().unwrap())
                }],
                "isError": false
            }
        }),
        None,
    )
}

fn write_external_mcp_config(external_addr: SocketAddr) -> PathBuf {
    let path = std::env::temp_dir().join(format!("stackchan-mcp-{}.json", uuid::Uuid::new_v4()));
    std::fs::write(
        &path,
        serde_json::to_vec_pretty(&json!({
            "mcpServers": {
                "Home Assistant": {
                    "url": format!("http://{external_addr}/api/mcp"),
                    "headers": {
                        "Authorization": "Bearer test-token"
                    }
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    path
}

fn json_response_with_session(body: Value, session_id: Option<&str>) -> Response {
    let mut response = Json(body).into_response();
    response.headers_mut().insert(
        axum::http::header::CONTENT_TYPE,
        "application/json".parse().unwrap(),
    );
    if let Some(session_id) = session_id {
        response
            .headers_mut()
            .insert("Mcp-Session-Id", session_id.parse().unwrap());
    }
    response
}
