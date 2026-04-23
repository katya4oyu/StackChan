use std::{collections::HashMap, net::SocketAddr, time::Duration};

use anyhow::{Context, Result};
use rumqttd::{Broker, Config as BrokerConfig, ConnectionSettings, RouterConfig, ServerSettings};
use tracing::info;

pub async fn start_embedded(endpoint: &str) -> Result<()> {
    let listen: SocketAddr = endpoint.parse().with_context(|| {
        format!("embedded MQTT broker requires socket address endpoint, got {endpoint}")
    })?;

    let mut v4 = HashMap::new();
    v4.insert(
        "local".to_owned(),
        ServerSettings {
            name: "local".into(),
            listen,
            tls: None,
            next_connection_delay_ms: 1,
            connections: ConnectionSettings {
                connection_timeout_ms: 5_000,
                max_payload_size: 1024 * 1024,
                max_inflight_count: 100,
                auth: None,
                external_auth: None,
                dynamic_filters: true,
            },
        },
    );

    let config = BrokerConfig {
        id: 0,
        router: RouterConfig {
            max_connections: 100,
            max_outgoing_packet_count: 200,
            max_segment_size: 1024 * 1024,
            max_segment_count: 10,
            custom_segment: None,
            initialized_filters: None,
            shared_subscriptions_strategy: Default::default(),
        },
        v4: Some(v4),
        v5: None,
        ws: None,
        cluster: None,
        console: None,
        bridge: None,
        prometheus: None,
        metrics: None,
    };

    std::thread::spawn(move || {
        let mut broker = Broker::new(config);
        if let Err(error) = broker.start() {
            tracing::error!(%error, "embedded mqtt broker terminated");
        }
    });

    tokio::time::sleep(Duration::from_millis(150)).await;
    info!(listen = %listen, "embedded mqtt broker started");
    Ok(())
}
