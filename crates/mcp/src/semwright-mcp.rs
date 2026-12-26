use clap::Parser;
use rmcp::ServiceExt;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};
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
    /// Keep this server to a part of a document: `blender=Attic` for a collection,
    /// `libreoffice=budget.ods#A1:B8` for some cells, `godot=res://main.tscn#Shelf` for a node
    /// and what is below it. Repeat it for more. A change that reaches anything else of that
    /// application asks you first.
    #[arg(long = "part", value_name = "APP=PLACE", value_parser = part)]
    parts: Vec<(String, String)>,
}
fn part(value: &str) -> Result<(String, String), String> {
    match value.split_once('=') {
        Some((app, place)) if !app.is_empty() && !place.is_empty() => {
            Ok((app.into(), place.into()))
        }
        _ => Err("write it as APP=PLACE, for example blender=Attic".into()),
    }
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
    let mut parts = BTreeMap::<String, BTreeSet<String>>::new();
    for (app, place) in args.parts {
        parts.entry(app).or_default().insert(place);
    }
    let mut handler = semwright_mcp::Server::new(socket, args.session_file)?.with_parts(parts);
    if args.start_broker {
        handler = handler.with_autostart(semwright_mcp::autostart::Autostart::from_current_exe()?);
    }
    let ending = handler.clone();
    let server = handler.serve(rmcp::transport::stdio()).await?;
    let result = tokio::select! {
        result = server.waiting() => Some(result),
        () = asked_to_stop() => None,
    };
    ending.leave().await;
    match result {
        Some(result) => {
            result?;
            Ok(())
        }
        // The read of the open standard input would hold a normal return.
        None => std::process::exit(0),
    }
}
/// Some clients stop their servers with a signal instead of closing the standard input.
async fn asked_to_stop() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let Ok(mut terminate) = signal(SignalKind::terminate()) else {
            return std::future::pending().await;
        };
        tokio::select! {
            _ = terminate.recv() => {}
            _ = tokio::signal::ctrl_c() => {}
        }
    }
    #[cfg(not(unix))]
    if tokio::signal::ctrl_c().await.is_err() {
        std::future::pending().await
    }
}
