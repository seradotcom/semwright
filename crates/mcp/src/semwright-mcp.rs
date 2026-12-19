use clap::Parser;
use rmcp::ServiceExt;
use std::path::PathBuf;
#[derive(Parser)]
#[command(
    version,
    about = "Semwright MCP over stdio; broker policy is always authoritative"
)]
struct Args {
    #[arg(long, env = "SEMWRIGHT_SOCKET")]
    socket: Option<PathBuf>,
    #[arg(long)]
    session_file: Option<PathBuf>,
    /// Start the sibling broker with the owner's config when it is not running.
    /// Creates only the observe-only config through `semwright setup` when none exists.
    #[arg(long, env = "SEMWRIGHT_MCP_START_BROKER")]
    start_broker: bool,
}
#[tokio::main]
async fn main() {
    if let Err(error) = run().await {
        eprintln!("semwright-mcp: {error}");
        std::process::exit(1);
    }
}
async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse();
    let socket = args
        .socket
        .map(Ok)
        .unwrap_or_else(semwright_protocol::default_socket)?;
    let mut handler = semwright_mcp::Server::new(socket, args.session_file)?;
    if args.start_broker {
        handler = handler.with_autostart(semwright_mcp::autostart::Autostart::from_current_exe()?);
    }
    let server = handler.serve(rmcp::transport::stdio()).await?;
    server.waiting().await?;
    Ok(())
}
