mod bridge;
mod client;
mod db;
mod mcp;
mod server;

use anyhow::Result;
use clap::{Parser, Subcommand};
use client::{Config, HubClient};
use serde_json::{json, Value};
use std::time::Duration;

#[derive(Parser)]
#[command(
    name = "hivewire",
    version,
    about = "Real-time hub that lets AI coding agents on different machines work on one project together"
)]
struct Cli {
    /// Client config file (default: $HIVEWIRE_CONFIG or ~/.config/hivewire/config.json)
    #[arg(long, global = true)]
    config: Option<String>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the hub (on the server)
    Server {
        #[arg(long, default_value = "127.0.0.1:7700")]
        bind: String,
        #[arg(long, default_value = "/var/lib/hivewire/hivewire.db")]
        db: String,
        /// QA rejections before a task is escalated to the lead
        #[arg(long, default_value_t = 3)]
        max_bounces: i64,
    },
    /// Manage agents (on the server, directly on the database)
    Admin {
        #[arg(long, default_value = "/var/lib/hivewire/hivewire.db")]
        db: String,
        #[command(subcommand)]
        action: Admin,
    },
    /// MCP server with a push channel, for Claude Code
    Channel,
    /// MCP server with tools only (OpenCode, Antigravity, Hermes, Codex…)
    Mcp,
    /// Wake a harness by running a command whenever messages arrive
    Bridge {
        /// Shell command; the text arrives in $HIVEWIRE_MESSAGE (also $HIVEWIRE_FROM, $HIVEWIRE_TASK, $HIVEWIRE_KIND)
        #[arg(long)]
        exec: String,
        #[arg(long, default_value_t = 30)]
        timeout_min: u64,
    },
    /// Watch your incoming messages live (for humans)
    Watch,
    /// Send a message (use @mentions: @dev, @qa, @ceo, @all)
    Say {
        message: String,
        #[arg(long)]
        to: Option<String>,
        #[arg(long)]
        task: Option<String>,
    },
    /// Call any hub operation: hivewire call board '{}'
    Call {
        op: String,
        #[arg(default_value = "{}")]
        args: String,
    },
}

#[derive(Subcommand)]
enum Admin {
    /// Register an agent and print its token (shown only once)
    AddAgent {
        #[arg(long)]
        project: String,
        #[arg(long)]
        name: String,
        /// ceo, dev, qa, human or any custom role
        #[arg(long)]
        role: String,
    },
    /// List registered agents
    List,
    /// Revoke an agent's token
    Revoke {
        #[arg(long)]
        project: String,
        #[arg(long)]
        name: String,
    },
}

async fn connect(cfg: Option<&str>) -> Result<(HubClient, tokio::sync::mpsc::UnboundedReceiver<Value>)> {
    let (hub, ev) = HubClient::start(Config::load(cfg)?);
    match hub.wait_ready(Duration::from_secs(20)).await {
        Some(me) => eprintln!(
            "[hivewire] connected as @{} ({}) in {}",
            me["name"].as_str().unwrap_or("?"),
            me["role"].as_str().unwrap_or("?"),
            me["project"].as_str().unwrap_or("?")
        ),
        None => anyhow::bail!("could not connect to the hub"),
    }
    Ok((hub, ev))
}

async fn shutdown_signal() {
    use tokio::signal::unix::{signal, SignalKind};
    let (mut term, mut int, mut hup) = match (
        signal(SignalKind::terminate()),
        signal(SignalKind::interrupt()),
        signal(SignalKind::hangup()),
    ) {
        (Ok(a), Ok(b), Ok(c)) => (a, b, c),
        _ => return std::future::pending().await,
    };
    tokio::select! {
        _ = term.recv() => {}
        _ = int.recv() => {}
        _ = hup.recv() => {}
    }
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let result = tokio::select! {
        r = run(cli) => r,
        _ = shutdown_signal() => Ok(()),
    };
    client::kill_tunnels();
    result
}

async fn run(cli: Cli) -> Result<()> {
    let cfg = cli.config.as_deref();
    match cli.cmd {
        Cmd::Server { bind, db, max_bounces } => server::run(&bind, &db, max_bounces).await,
        Cmd::Admin { db, action } => {
            let st = db::Store::open(&db, 3)?;
            match action {
                Admin::AddAgent { project, name, role } => {
                    let token = st.add_agent(&project, &name, &role)?;
                    println!("{token}");
                    eprintln!("Agent @{name} ({role}) registered in '{project}'. Save the token: it is not shown again.");
                }
                Admin::List => {
                    for (p, n, r) in st.list_agents()? {
                        println!("{p}\t{n}\t{r}");
                    }
                }
                Admin::Revoke { project, name } => println!("revoked: {}", st.revoke_agent(&project, &name)?),
            }
            Ok(())
        }
        Cmd::Channel => mcp::run(Config::load(cfg)?, true).await,
        Cmd::Mcp => mcp::run(Config::load(cfg)?, false).await,
        Cmd::Bridge { exec, timeout_min } => bridge::run(Config::load(cfg)?, exec, timeout_min).await,
        Cmd::Watch => {
            let (hub, mut ev) = connect(cfg).await?;
            while let Some(m) = ev.recv().await {
                let task = m["task"].as_str().map(|t| format!(" [{t}]")).unwrap_or_default();
                println!(
                    "\n@{} ({}){task}:\n{}",
                    m["from"].as_str().unwrap_or("?"),
                    m["kind"].as_str().unwrap_or(""),
                    m["body"].as_str().unwrap_or("")
                );
                if let Some(id) = m["id"].as_i64() {
                    hub.ack(vec![id]);
                }
            }
            Ok(())
        }
        Cmd::Say { message, to, task } => {
            let (hub, _ev) = connect(cfg).await?;
            let mut args = json!({"message": message});
            if let Some(p) = to {
                args["to"] = json!(p);
            }
            if let Some(t) = task {
                args["task"] = json!(t);
            }
            println!("{}", serde_json::to_string_pretty(&hub.request("send", args).await?)?);
            Ok(())
        }
        Cmd::Call { op, args } => {
            let (hub, _ev) = connect(cfg).await?;
            let args: Value = serde_json::from_str(&args)?;
            println!("{}", serde_json::to_string_pretty(&hub.request(&op, args).await?)?);
            Ok(())
        }
    }
}
