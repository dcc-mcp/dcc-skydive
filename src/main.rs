//! Independent Windows CLI bootstrap for the CueMesh-backed standalone client.
//!
//! Text-only interim milestone: no microphone, screen capture, credential copy
//! or implicit Desktop dependency. All backend state lives in CueMesh.

use std::io::{self, BufRead};

use clap::{Parser, Subcommand};
use dcc_skydive::cuemesh::{Client, Handshake};
use serde_json::{Value, json};

#[derive(Debug, Parser)]
#[command(
    name = "dcc-skydive",
    version,
    about = "Standalone creative assistant bootstrap (text-only interim milestone)"
)]
struct Cli {
    /// CueMesh v1 service URL.
    #[arg(long, env = "CUEMESH_API_URL", default_value = "http://127.0.0.1:7474")]
    url: String,

    /// Explicit CueMesh owner token supplied by the user; never read from other products.
    #[arg(long, env = "CUEMESH_TOKEN")]
    token: Option<String>,

    /// Exact existing CueMesh conversation id to reopen.
    #[arg(long, env = "DCC_SKYDIVE_SESSION")]
    session: Option<String>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Report client version, CueMesh version/health and readiness without side effects.
    Status,
    /// Verify CueMesh identity, health and authenticated account/workspace.
    Connect,
    /// Start or reopen one text session and send a single prompt.
    Prompt {
        /// Message text; omit to read one line from stdin.
        #[arg(long)]
        text: Option<String>,
    },
    /// Run one interactive text session; type /quit or /stop to end.
    Session,
    /// Start or reopen one conversation without sending a prompt.
    OpenSession,
    /// List conversations visible to the authenticated account/workspace.
    Sessions,
    /// Show the conversation history for the bound session.
    History,
    /// Cancel an active CueMesh run by exact id.
    Cancel {
        #[arg(long)]
        run_id: String,
    },
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    match run(cli).await {
        Ok(()) => {}
        Err(err) => {
            eprintln!("error: {err}");
            std::process::exit(1);
        }
    }
}

fn client(cli: &Cli) -> Result<Client, dcc_skydive::cuemesh::Error> {
    let token = cli.token.as_deref().unwrap_or_default();
    Client::new(&cli.url, token)
}

fn handshake_report(handshake: &Handshake) -> Value {
    json!({
        "product": handshake.runtime.product,
        "version": handshake.runtime.version,
        "api_version": handshake.runtime.api_version,
        "mode": handshake.runtime.mode,
        "instance_id": handshake.runtime.instance_id,
        "database": handshake.runtime.database,
        "profile": handshake.runtime.profile,
        "account_id": handshake.account.account_id,
        "subject_id": handshake.account.subject_id,
        "auth_method": handshake.account.auth_method,
        "roles": handshake.account.roles,
        "scopes": handshake.account.scopes,
        "providers": handshake.providers.iter().map(|p| json!({
            "id": p.id,
            "configuration_status": p.configuration_status,
            "health_status": p.health_status,
            "auth_status": p.auth_status,
        })).collect::<Vec<_>>(),
    })
}

async fn run(cli: Cli) -> Result<(), Box<dyn std::error::Error>> {
    let client = client(&cli)?;
    match &cli.command {
        Command::Status => {
            let status = json!({
                "client": "dcc-skydive",
                "client_version": env!("CARGO_PKG_VERSION"),
                "mode": "text-only-interim",
                "voice": "unavailable",
                "capture": "disabled",
                "readiness": "not_ready",
                "capability_gaps": [
                    "live microphone/voice WebRTC transport not implemented",
                    "screen or window capture is off until explicitly enabled",
                    "DCC-CUA and DCC MCP execution are not wired in this bootstrap",
                ],
                "cuemesh": match client.handshake().await {
                    Ok(handshake) => json!({
                        "health": "ready",
                        "details": handshake_report(&handshake),
                    }),
                    Err(err) => json!({ "health": "unavailable", "reason": err.to_string() }),
                },
            });
            println!("{}", serde_json::to_string_pretty(&status)?);
        }
        Command::Connect => {
            let handshake = client.handshake().await?;
            println!(
                "{}",
                serde_json::to_string_pretty(&handshake_report(&handshake))?
            );
        }
        Command::Sessions => {
            let _ = client.handshake().await?;
            let sessions = client.sessions().await?;
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({ "sessions": sessions }))?
            );
        }
        Command::OpenSession => {
            let handshake = client.handshake().await?;
            let agent = default_agent(&handshake);
            let session = client.open_session(cli.session.as_deref(), agent).await?;
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "session_id": session.id,
                    "agent_id": session.agent_id,
                    "title": session.title,
                }))?
            );
        }
        Command::History => {
            let session_id = require_session(cli.session.as_deref())?;
            let _ = client.handshake().await?;
            let history = client.messages(session_id).await?;
            println!("{}", serde_json::to_string_pretty(&history)?);
        }
        Command::Prompt { text } => {
            let handshake = client.handshake().await?;
            let text = match text {
                Some(text) => text.clone(),
                None => read_one_line()?,
            };
            let outcome = send_turn(&client, &cli, &handshake, &text).await?;
            println!("{}", serde_json::to_string_pretty(&outcome)?);
        }
        Command::Session => {
            let handshake = client.handshake().await?;
            let agent = default_agent(&handshake);
            let session = client.open_session(cli.session.as_deref(), agent).await?;
            println!("connected session {}", session.id);
            println!("text-only mode: no capture or microphone active; /quit or /stop to hang up");
            let stdin = io::stdin();
            for line in stdin.lock().lines() {
                let line = line?;
                let text = line.trim();
                if text.is_empty() {
                    continue;
                }
                if matches!(text, "/quit" | "/exit" | "/stop") {
                    println!("hang up: conversation {} preserved in CueMesh", session.id);
                    break;
                }
                let outcome = send_turn(&client, &cli, &handshake, text).await?;
                println!("{}", serde_json::to_string_pretty(&outcome)?);
            }
        }
        Command::Cancel { run_id } => {
            let _ = client.handshake().await?;
            let outcome = client.cancel_run(run_id).await?;
            println!("{}", serde_json::to_string_pretty(&outcome)?);
        }
    }
    Ok(())
}

async fn send_turn(
    client: &Client,
    cli: &Cli,
    handshake: &Handshake,
    text: &str,
) -> Result<Value, Box<dyn std::error::Error>> {
    let agent = default_agent(handshake);
    let session = client.open_session(cli.session.as_deref(), agent).await?;
    let run = client.create_run(&session.id, text).await?;
    Ok(json!({
        "session_id": session.id,
        "agent_id": agent,
        "run": run,
        "voice": "unavailable",
        "capture": "disabled",
    }))
}

fn default_agent(handshake: &Handshake) -> &str {
    handshake
        .providers
        .iter()
        .find(|p| p.configuration_status == "configured" && p.health_status == "ready")
        .map(|p| p.id.as_str())
        .or_else(|| handshake.providers.first().map(|p| p.id.as_str()))
        .unwrap_or("codex")
}

fn require_session(session: Option<&str>) -> Result<&str, Box<dyn std::error::Error>> {
    session.ok_or_else(|| "no session id: pass --session <id>".into())
}

fn read_one_line() -> Result<String, Box<dyn std::error::Error>> {
    let mut line = String::new();
    io::stdin().lock().read_line(&mut line)?;
    let text = line.trim().to_string();
    if text.is_empty() {
        return Err("prompt text must not be empty".into());
    }
    Ok(text)
}
