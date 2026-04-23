use anyhow::Result;
use tokio::net::TcpListener;
use tracing::info;
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

use stackchan_local_gateway::{build_app, config::AppConfig, mqtt_udp, state::AppState};

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "stackchan_local_gateway=info,tower_http=info".into()),
        )
        .with(tracing_subscriber::fmt::layer())
        .init();

    let config = AppConfig::from_env()?;
    let state = AppState::new(config.clone()).await?;
    mqtt_udp::start(state.clone()).await?;

    let app = build_app(state);

    let listener = TcpListener::bind(config.http_bind).await?;
    let bind_url = format!("http://{}/", config.http_bind);
    let emulator_url = format!("http://{}:{}/", config.public_host, config.public_port);
    info!(
        listen = %config.http_bind,
        bind_url = %bind_url,
        emulator_url = %emulator_url,
        "stackchan local gateway listening"
    );
    println!("StackChan Local Gateway");
    println!("  bind: {bind_url}");
    println!("  emulator: {emulator_url}");
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .await?;
    Ok(())
}
