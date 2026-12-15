//! `lore-mcp`: the MCP server on its own (same as `lore mcp`; kept for
//! existing client configs). `--http ADDR` serves streamable HTTP at /mcp.

use anyhow::Result;
use clap::Parser;

#[derive(Parser)]
#[command(about = "MCP server over the lore corpus")]
struct Args {
    /// Path to lore.db (opened read-only).
    #[arg(long, env = "LORE_DB", default_value = "data/lore.db")]
    db: String,
    /// Serve streamable HTTP on this address instead of stdio (e.g. 127.0.0.1:8095).
    #[arg(long)]
    http: Option<String>,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();
    let args = Args::parse();
    match args.http {
        None => lore_mcp::serve_stdio(args.db).await,
        Some(addr) => {
            let db = args.db.clone();
            let lore = tokio::task::spawn_blocking(move || lore_query::Lore::open(&db)).await??;
            let lore = std::sync::Arc::new(lore);
            lore_mcp::spawn_refresh(lore.clone());
            let app: axum::Router = lore_mcp::router(lore);
            let listener = tokio::net::TcpListener::bind(&addr).await?;
            tracing::info!("lore-mcp on http://{addr}/mcp");
            axum::serve(listener, app).await?;
            Ok(())
        }
    }
}
