//! Text commands and diagnostics for DCC SkyDive.
//!
//! CLI mode uses no microphone, screen capture, credential copy
//! or implicit Desktop dependency. All backend state lives in CueMesh.

use std::io::{self, BufRead};

use clap::{Parser, Subcommand};
use dcc_skydive::cuemesh::{Client, Handshake};
use serde_json::{Value, json};

#[derive(Debug, Parser)]
#[command(
    name = "dcc-skydive-cli",
    version,
    about = "DCC SkyDive CueMesh text client"
)]
struct Cli {
    /// CueMesh v1 service URL.
    #[arg(long, env = "CUEMESH_API_URL", default_value = "http://127.0.0.1:7474")]
    url: String,

    /// Explicit CueMesh owner token supplied by the user; never read from other products.
    #[arg(long, env = "CUEMESH_TOKEN", hide_env_values = true)]
    token: Option<String>,

    /// Exact existing CueMesh conversation id to reopen.
    #[arg(long, env = "DCC_SKYDIVE_SESSION")]
    session: Option<String>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Inspect the pinned Windows key vocabulary, or classify a chord. No input or network access.
    Keyboard {
        #[arg(long)]
        chord: Option<String>,
    },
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
    if let Command::Keyboard { chord } = &cli.command {
        let data = if let Some(raw) = chord {
            let parsed = dcc_skydive::keyboard::describe(raw)
                .ok_or("unknown key or invalid modifier combination")?;
            serde_json::to_value(parsed)?
        } else {
            serde_json::to_value(&*dcc_skydive::keyboard::WINDOWS)?
        };
        println!("{}", serde_json::to_string(&data)?);
        return Ok(());
    }
    let client = client(&cli)?;
    match &cli.command {
        Command::Keyboard { .. } => unreachable!("handled locally"),
        Command::Status => {
            let status = json!({
                "client": "dcc-skydive-cli",
                "client_version": env!("CARGO_PKG_VERSION"),
                "mode": "cli",
                "voice": "dcc-skydive.exe",
                "capture": "disabled",

                "capability_gaps": [
                    "Use the Windows application for voice and WebRTC",
                    "screen or window capture is off until explicitly enabled",
                    "The CLI never issues desktop input",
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
            let agent = default_agent(&handshake);
            let session = client.open_session(cli.session.as_deref(), agent).await?;
            let outcome = send_turn(&client, &handshake, &text, &session).await?;
            println!("{}", serde_json::to_string_pretty(&outcome)?);
        }
        Command::Session => {
            let handshake = client.handshake().await?;
            let agent = default_agent(&handshake);
            let session = client.open_session(cli.session.as_deref(), agent).await?;
            println!("connected session {}", session.id);
            println!("text-only mode: no capture or microphone active; /quit or /stop to hang up");
            let stdin = io::stdin();
            run_interactive_session(&client, &handshake, &session, stdin.lock()).await?;
        }
        Command::Cancel { run_id } => {
            let _ = client.handshake().await?;
            let outcome = client.cancel_run(run_id).await?;
            println!("{}", serde_json::to_string_pretty(&outcome)?);
        }
    }
    Ok(())
}

fn receipt(
    handshake: &Handshake,
    text: &str,
    session: &dcc_skydive::cuemesh::SessionSummary,
    run: Value,
) -> Value {
    let agent_id = if session.agent_id.is_empty() {
        default_agent(handshake).to_string()
    } else {
        session.agent_id.clone()
    };
    json!({
        "session_id": session.id,
        "agent_id": agent_id,
        "text": text,
        "run": run,
        "voice": "dcc-skydive.exe",
        "capture": "disabled",
    })
}

async fn send_turn(
    client: &Client,
    handshake: &Handshake,
    text: &str,
    session: &dcc_skydive::cuemesh::SessionSummary,
) -> Result<Value, Box<dyn std::error::Error>> {
    let run = client.create_run(&session.id, text).await?;
    Ok(receipt(handshake, text, session, run))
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
    let id = session.ok_or("no session id: pass --session <id>")?;
    if id.trim().is_empty() {
        return Err("session id must not be blank".into());
    }
    Ok(id)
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

async fn run_interactive_session(
    client: &Client,
    handshake: &Handshake,
    session: &dcc_skydive::cuemesh::SessionSummary,
    input: impl BufRead,
) -> Result<Vec<Value>, Box<dyn std::error::Error>> {
    let mut receipts = Vec::new();
    for line in input.lines() {
        let text = line?.trim().to_string();
        if text.is_empty() {
            continue;
        }
        if matches!(text.as_str(), "/quit" | "/exit" | "/stop") {
            println!("hang up: conversation {} preserved in CueMesh", session.id);
            break;
        }
        let outcome = send_turn(client, handshake, &text, session).await?;
        receipts.push(outcome.clone());
        println!("{}", serde_json::to_string_pretty(&outcome)?);
    }
    Ok(receipts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;
    use std::io::Cursor;

    #[tokio::test]
    async fn interactive_loop_reuses_one_session_across_turns() {
        let runtime = serde_json::from_value(json!({
            "product": "CueMesh",
            "version": "0.14.1",
            "api_version": "v1",
            "mode": "standalone",
            "bind": "127.0.0.1:7474",
            "instance_id": "instance-1",
            "database": "cuemesh",
            "profile": "default"
        }))
        .unwrap();
        let account = serde_json::from_value(json!({
            "account_id": "account-1",
            "subject_id": "subject-1",
            "auth_method": "token"
        }))
        .unwrap();
        let handshake = Handshake {
            runtime,
            account,
            providers: vec![],
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut paths = Vec::new();
            let mut turns = 0;
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut buf = [0_u8; 4096];
                let read = stream.read(&mut buf).await.unwrap();
                let request = String::from_utf8_lossy(&buf[..read]).to_string();
                let first_line = request.lines().next().unwrap_or_default().to_string();
                assert_eq!(
                    first_line, "POST /api/v1/sessions/session-a/runs HTTP/1.1",
                    "every turn must target the already-open session"
                );
                paths.push(first_line);
                turns += 1;
                let body = json!({ "run_id": format!("run-{turns}") }).to_string();
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(response.as_bytes()).await.unwrap();
            }
            (paths, turns)
        });

        let client = Client::new(format!("http://{addr}"), "token").unwrap();
        let session = dcc_skydive::cuemesh::SessionSummary {
            id: "session-a".into(),
            agent_id: "agent-from-session".into(),
            title: None,
        };
        let receipts = run_interactive_session(
            &client,
            &handshake,
            &session,
            Cursor::new("first turn\n\nsecond turn\n/quit\nignored\n"),
        )
        .await
        .unwrap();
        let (paths, turns) = server.await.unwrap();
        assert_eq!(turns, 2);
        assert_eq!(receipts.len(), 2);
        assert!(
            receipts
                .iter()
                .all(|r| r["session_id"] == "session-a" && r["agent_id"] == "agent-from-session")
        );
        assert_eq!(receipts[0]["text"], "first turn");
        assert_eq!(receipts[1]["text"], "second turn");
        assert_eq!(
            paths
                .iter()
                .filter(|p| p.starts_with("POST /api/v1/sessions/"))
                .count(),
            2,
            "each turn should create exactly one run, never a new session"
        );
        assert!(!paths.iter().any(|p| p.contains("/quit")));
    }

    #[test]
    fn help_hides_owner_token_from_env() {
        // SAFETY: this test runs in its own process binary; no other test reads CUEMESH_TOKEN.
        unsafe { std::env::set_var("CUEMESH_TOKEN", "help-leak-canary-token") };
        let cli = Cli::try_parse_from([
            "dcc-skydive-cli",
            "--url",
            "http://127.0.0.1:7474",
            "status",
        ])
        .unwrap();
        assert_eq!(cli.token.as_deref(), Some("help-leak-canary-token"));
        let help = Cli::command().render_help().to_string();
        assert!(!help.contains("help-leak-canary-token"));
        assert!(!help.contains("CUEMESH_TOKEN="));
        unsafe { std::env::remove_var("CUEMESH_TOKEN") };
    }

    #[test]
    fn blank_session_is_rejected() {
        assert!(require_session(Some("   ")).is_err());
        assert_eq!(require_session(Some("session-1")).unwrap(), "session-1");
    }

    #[tokio::test]
    async fn interactive_input_errors_are_not_swallowed() {
        struct FailingReader;
        impl io::Read for FailingReader {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::new(io::ErrorKind::InvalidData, "corrupt stdin"))
            }
        }
        let handshake = Handshake {
            runtime: serde_json::from_value(json!({
                "product": "CueMesh",
                "version": "0.14.1",
                "api_version": "v1",
                "mode": "standalone",
                "bind": "127.0.0.1:7474",
                "instance_id": "instance-1",
                "database": "cuemesh",
                "profile": "default"
            }))
            .unwrap(),
            account: serde_json::from_value(json!({
                "account_id": "account-1",
                "subject_id": "subject-1",
                "auth_method": "token"
            }))
            .unwrap(),
            providers: vec![],
        };
        let client = Client::new("http://127.0.0.1:7474", "token").unwrap();
        let session = dcc_skydive::cuemesh::SessionSummary {
            id: "session-a".into(),
            agent_id: "agent-a".into(),
            title: None,
        };
        let err = run_interactive_session(
            &client,
            &handshake,
            &session,
            io::BufReader::new(FailingReader),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("corrupt stdin"));
    }
}
