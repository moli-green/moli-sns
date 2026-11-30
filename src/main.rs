mod jxl;
mod veilid_node;
mod web;

use anyhow::Result;
use clap::Parser;
use tracing::info;

use crate::veilid_node::MoliNode;

#[derive(Parser, Debug)]
#[command(name = "moli-sns", about = "Veilid + JXL SNS Prototype")]
struct Args {
    /// Local HTTP server port
    #[arg(long, default_value_t = 3001)]
    port: u16,

    /// Display name for this node's author
    #[arg(long, default_value = "Alice")]
    name: String,

    /// Directory to store Veilid node state
    #[arg(long, default_value = "./data/alice")]
    data_dir: String,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "moli_sns=info,veilid_core=warn".into()),
        )
        .init();

    let args = Args::parse();
    info!(
        "Starting Moli SNS node '{}' on http://127.0.0.1:{} (data: {})",
        args.name, args.port, args.data_dir
    );

    let node = MoliNode::start(args.name, args.data_dir).await?;
    let app = web::router(node);

    let listener = tokio::net::TcpListener::bind(("127.0.0.1", args.port)).await?;
    info!("Web UI available at http://127.0.0.1:{}", args.port);
    axum::serve(listener, app).await?;

    Ok(())
}
