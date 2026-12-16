//! Rowveil server: serves the web UI in a browser (local use and Docker).

use clap::Parser;
use rowveil::{default_data_dir, router, Options};
use std::net::SocketAddr;
use std::path::PathBuf;

#[derive(clap::Subcommand, Debug)]
enum Command {
    /// Run the MCP server on stdin / stdout: gives AI tools access to the saved connections.
    Mcp,
}

#[derive(Parser, Debug)]
#[command(name = "rowveil-server", version, about = "Rowveil: database explorer and query tool (web server)")]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
    /// Database URL to open on start (postgres://, mysql://, sqlite://).
    #[arg(long, env = "DATABASE_URL")]
    url: Option<String>,
    /// Host to bind.
    #[arg(long, env = "STUDIO_HOST", default_value = "127.0.0.1")]
    host: String,
    /// Port to bind.
    #[arg(long, short, env = "STUDIO_PORT", default_value_t = 4983)]
    port: u16,
    /// Directory for saved connections.
    #[arg(long, env = "STUDIO_DATA_DIR", global = true)]
    data_dir: Option<PathBuf>,
    /// Do not open the browser on start.
    #[arg(long, env = "STUDIO_NO_OPEN")]
    no_open: bool,
    /// Block all data changes.
    #[arg(long, env = "STUDIO_READ_ONLY", global = true)]
    read_only: bool,
    /// Basic auth user (auth is enabled when a password is set).
    #[arg(long, env = "STUDIO_USER", default_value = "admin")]
    user: String,
    /// Basic auth password.
    #[arg(long, env = "STUDIO_PASSWORD")]
    password: Option<String>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    if let Some(Command::Mcp) = cli.command {
        // stdout carries the protocol: no log, no browser.
        return rowveil::mcp::serve(cli.url, cli.data_dir.unwrap_or_else(default_data_dir), cli.read_only).await;
    }
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "rowveil=info,warn".into()),
        )
        .init();
    let opts = Options {
        url: cli.url.clone(),
        data_dir: cli.data_dir.clone().unwrap_or_else(default_data_dir),
        read_only: cli.read_only,
        basic_auth: cli.password.clone().map(|p| (cli.user.clone(), p)),
        app_token: None,
    };
    let (app, store) = router(&opts);
    let addr: SocketAddr = format!("{}:{}", cli.host, cli.port).parse()?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let shown_host = if cli.host == "0.0.0.0" { "localhost" } else { cli.host.as_str() };
    let url = format!("http://{shown_host}:{}", cli.port);
    println!("\n  Rowveil is running at {url}");
    println!("  Saved connections: {}\n", store.display());
    if !cli.no_open {
        let _ = open::that_detached(&url);
    }
    axum::serve(listener, app).with_graceful_shutdown(async {
        let _ = tokio::signal::ctrl_c().await;
    })
    .await?;
    Ok(())
}
