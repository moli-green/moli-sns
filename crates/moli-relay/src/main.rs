use std::sync::Arc;

use anyhow::{Context, Result};
use clap::Parser;
use tracing::info;
use veilid_core::{
    VEILID_CAPABILITY_DHT, VeilidConfig, VeilidUpdate, api_startup,
};

#[derive(Parser, Debug)]
#[command(name = "moli-relay", about = "Lightweight DHTV-disabled Veilid WSS Relay")]
struct Args {
    #[arg(long, default_value = "/var/lib/moli-relay")]
    data_dir: String,

    #[arg(long, default_value = "127.0.0.1:5152")]
    wss_listen: String,

    #[arg(long, default_value = "wss://moli-green.is/veilid-ws")]
    wss_url: String,

    #[arg(long, default_value = "veilid-ws")]
    wss_path: String,

    #[arg(long, default_value = ":5151")]
    p2p_listen: String,

    #[arg(long, default_value_t = 96)]
    max_connections: u32,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "moli_relay=info,veilid_core=warn".into()),
        )
        .init();

    let args = Args::parse();
    std::fs::create_dir_all(&args.data_dir).context("failed to create data_dir")?;

    let mut config = VeilidConfig::new(
        "moli-relay",
        "moli",
        "relay",
        Some(&args.data_dir),
        Some(&args.data_dir),
    );

    // Disable OS keyring prompts
    config.protected_store.always_use_insecure_storage = true;
    config.protected_store.allow_insecure_fallback = true;

    // Disable DHT storage capability so this server does NOT store third-party DHT chunks
    config.capabilities.disable = vec![VEILID_CAPABILITY_DHT];

    // Limit total connections to protect VPS memory & bandwidth
    config.network.max_connections = args.max_connections.clamp(32, 512);
    config.network.routing_table.serve_direct_bootstrap = true;

    // P2P UDP/TCP on public interface
    config.network.protocol.udp.enabled = true;
    config.network.protocol.udp.listen_address = args.p2p_listen.clone();
    config.network.protocol.tcp.connect = true;
    config.network.protocol.tcp.listen = true;
    config.network.protocol.tcp.listen_address = args.p2p_listen.clone();

    // Plain WS disabled; WSS enabled on loopback for Nginx reverse proxy
    config.network.protocol.ws.connect = true;
    config.network.protocol.ws.listen = false;
    config.network.protocol.wss.connect = true;
    config.network.protocol.wss.listen = true;
    config.network.protocol.wss.listen_address = args.wss_listen.clone();
    config.network.protocol.wss.path = args.wss_path.clone();
    config.network.protocol.wss.url = Some(args.wss_url.clone());

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<VeilidUpdate>();
    let cb = Arc::new(move |u: VeilidUpdate| {
        let _ = tx.send(u);
    });

    let api = api_startup(cb, config).await.context("api_startup failed")?;
    api.attach().await.context("attach failed")?;
    if let Ok(st) = api.get_state().await {
        info!(
            "Relay public keys: {:?}",
            st.config.config.network.routing_table.public_keys
        );
    }
    info!(
        "moli-relay started (DHTV disabled, max_connections={}, wss_listen={}, wss_url={})",
        args.max_connections, args.wss_listen, args.wss_url
    );

    tokio::spawn(async move {
        while let Some(update) = rx.recv().await {
            if let VeilidUpdate::Attachment(att) = update {
                info!(
                    "Attachment: {:?}, public_internet_ready={}",
                    att.state, att.public_internet_ready
                );
            }
        }
    });

    tokio::signal::ctrl_c().await?;
    info!("Shutting down moli-relay...");
    api.shutdown().await;
    Ok(())
}
