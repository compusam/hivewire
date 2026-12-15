//! Hub client: opens (and reopens) the SSH tunnel, authenticates with its token,
//! sends requests and receives events pushed by the hub.

use anyhow::{anyhow, bail, Context, Result};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot, watch};
use tokio_tungstenite::tungstenite::Message;

#[derive(Deserialize, Clone)]
pub struct Tunnel {
    pub host: String,
    #[serde(default = "default_user")]
    pub user: String,
    pub key: Option<String>,
    #[serde(default = "default_ssh_port")]
    pub port: u16,
    #[serde(default = "default_remote_port")]
    pub remote_port: u16,
}
fn default_user() -> String {
    "hivewire".into()
}
fn default_ssh_port() -> u16 {
    22
}
fn default_remote_port() -> u16 {
    7700
}

#[derive(Deserialize, Clone)]
pub struct Config {
    pub token: String,
    #[serde(default)]
    pub hub: Option<String>,
    #[serde(default)]
    pub tunnel: Option<Tunnel>,
}

fn expand(p: &str) -> String {
    match (p.strip_prefix("~/"), std::env::var("HOME")) {
        (Some(rest), Ok(home)) => format!("{home}/{rest}"),
        _ => p.to_string(),
    }
}

impl Config {
    pub fn load(path: Option<&str>) -> Result<Self> {
        let path = path
            .map(str::to_string)
            .or_else(|| std::env::var("HIVEWIRE_CONFIG").ok())
            .unwrap_or_else(|| expand("~/.config/hivewire/config.json"));
        let path = expand(&path);
        let text = std::fs::read_to_string(&path).with_context(|| format!("could not read config file {path}"))?;
        let cfg: Config = serde_json::from_str(&text).with_context(|| format!("invalid config in {path}"))?;
        if cfg.hub.is_none() && cfg.tunnel.is_none() {
            bail!("the config needs 'tunnel' or 'hub'");
        }
        Ok(cfg)
    }
}

enum Cmd {
    Req { op: String, args: Value, reply: oneshot::Sender<Result<Value>> },
    Ack(Vec<i64>),
}

#[derive(Clone)]
pub struct HubClient {
    tx: mpsc::UnboundedSender<Cmd>,
    welcome: watch::Receiver<Option<Value>>,
}

impl HubClient {
    /// Starts the connection in the background. Returns the client and the event stream.
    pub fn start(cfg: Config) -> (Self, mpsc::UnboundedReceiver<Value>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let (ev_tx, ev_rx) = mpsc::unbounded_channel();
        let (w_tx, w_rx) = watch::channel(None);
        tokio::spawn(connection_loop(cfg, rx, ev_tx, w_tx));
        (Self { tx, welcome: w_rx }, ev_rx)
    }

    /// Waits until connected (or `max`). Returns the agent identity.
    pub async fn wait_ready(&self, max: Duration) -> Option<Value> {
        let mut w = self.welcome.clone();
        let fut = async {
            loop {
                if let Some(v) = w.borrow().clone() {
                    return Some(v);
                }
                if w.changed().await.is_err() {
                    return None;
                }
            }
        };
        tokio::time::timeout(max, fut).await.ok().flatten()
    }

    pub async fn request(&self, op: &str, args: Value) -> Result<Value> {
        if self.wait_ready(Duration::from_secs(10)).await.is_none() {
            bail!("hub unavailable (is the SSH tunnel or the server down?)");
        }
        let (reply, rx) = oneshot::channel();
        self.tx.send(Cmd::Req { op: op.into(), args, reply }).map_err(|_| anyhow!("client stopped"))?;
        tokio::time::timeout(Duration::from_secs(20), rx)
            .await
            .map_err(|_| anyhow!("the hub did not answer in time"))?
            .map_err(|_| anyhow!("connection lost"))?
    }

    pub fn ack(&self, ids: Vec<i64>) {
        if !ids.is_empty() {
            let _ = self.tx.send(Cmd::Ack(ids));
        }
    }
}

/// PIDs of live ssh tunnels, so they can be closed on SIGTERM/SIGINT/SIGHUP
/// (signals end the process without running destructors).
static TUNNEL_PIDS: Mutex<Vec<u32>> = Mutex::new(Vec::new());

/// Terminates every ssh tunnel this process opened.
pub fn kill_tunnels() {
    let pids: Vec<u32> = std::mem::take(&mut *TUNNEL_PIDS.lock().unwrap());
    for pid in pids {
        let _ = std::process::Command::new("kill").arg("-TERM").arg(pid.to_string()).status();
    }
}

/// Unregisters a tunnel PID when its session ends (the child is killed on drop).
struct TunnelGuard(Option<u32>);
impl Drop for TunnelGuard {
    fn drop(&mut self) {
        if let Some(pid) = self.0 {
            TUNNEL_PIDS.lock().unwrap().retain(|p| *p != pid);
        }
    }
}

fn free_port() -> Result<u16> {
    Ok(std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?.port())
}

async fn open_tunnel(t: &Tunnel) -> Result<(Child, String)> {
    let lp = free_port()?;
    let mut cmd = Command::new("ssh");
    cmd.args(["-N", "-T", "-o", "ExitOnForwardFailure=yes", "-o", "ServerAliveInterval=15", "-o", "ServerAliveCountMax=3", "-o", "BatchMode=yes", "-o", "StrictHostKeyChecking=accept-new"]);
    cmd.args(["-p", &t.port.to_string()]);
    if let Some(k) = &t.key {
        cmd.args(["-i", &expand(k), "-o", "IdentitiesOnly=yes"]);
    }
    cmd.arg("-L").arg(format!("127.0.0.1:{lp}:127.0.0.1:{}", t.remote_port));
    cmd.arg(format!("{}@{}", t.user, t.host));
    // never stdout: in channel mode stdout carries the MCP protocol.
    cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).kill_on_drop(true);
    let mut child = cmd.spawn().context("could not run ssh")?;
    if let Some(pid) = child.id() {
        TUNNEL_PIDS.lock().unwrap().push(pid);
    }
    for _ in 0..75 {
        if let Some(status) = child.try_wait()? {
            bail!("ssh exited ({status})");
        }
        if tokio::net::TcpStream::connect(("127.0.0.1", lp)).await.is_ok() {
            return Ok((child, format!("ws://127.0.0.1:{lp}/ws")));
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    bail!("the SSH tunnel did not open the local port in time")
}

async fn connection_loop(
    cfg: Config,
    mut rx: mpsc::UnboundedReceiver<Cmd>,
    ev_tx: mpsc::UnboundedSender<Value>,
    w_tx: watch::Sender<Option<Value>>,
) {
    let mut backoff = 1u64;
    loop {
        match session(&cfg, &mut rx, &ev_tx, &w_tx).await {
            Ok(()) => return, // the owning process is shutting down
            Err(e) => {
                let _ = w_tx.send(None);
                eprintln!("[hivewire] hub connection: {e:#}; retrying in {backoff}s");
                let fatal = e.to_string().contains("invalid token");
                tokio::time::sleep(Duration::from_secs(if fatal { 60 } else { backoff })).await;
                backoff = (backoff * 2).min(30);
            }
        }
        // Fail requests that queued up while disconnected.
        while let Ok(cmd) = rx.try_recv() {
            if let Cmd::Req { reply, .. } = cmd {
                let _ = reply.send(Err(anyhow!("connection lost")));
            }
        }
    }
}

async fn session(
    cfg: &Config,
    rx: &mut mpsc::UnboundedReceiver<Cmd>,
    ev_tx: &mpsc::UnboundedSender<Value>,
    w_tx: &watch::Sender<Option<Value>>,
) -> Result<()> {
    let (_child, _guard, url) = match &cfg.tunnel {
        Some(t) => {
            let (c, u) = open_tunnel(t).await?;
            let guard = TunnelGuard(c.id());
            (Some(c), guard, u)
        }
        None => (None, TunnelGuard(None), cfg.hub.clone().unwrap_or_default()),
    };
    let (ws, _) = tokio::time::timeout(Duration::from_secs(15), tokio_tungstenite::connect_async_with_config(&url, None, true))
        .await
        .map_err(|_| anyhow!("timed out connecting to {url}"))??;
    let (mut sink, mut stream) = ws.split();
    sink.send(Message::Text(json!({"op":"hello","token":cfg.token}).to_string().into())).await?;

    let mut pending: HashMap<u64, oneshot::Sender<Result<Value>>> = HashMap::new();
    let mut next_id = 1u64;
    let mut ping = tokio::time::interval(Duration::from_secs(20));
    let mut got_welcome = false;
    let deadline = tokio::time::sleep(Duration::from_secs(10));
    tokio::pin!(deadline);

    let result: Result<()> = loop {
        tokio::select! {
            _ = &mut deadline, if !got_welcome => break Err(anyhow!("the hub sent no welcome")),
            _ = ping.tick() => { if sink.send(Message::Ping(Vec::new().into())).await.is_err() { break Err(anyhow!("send failed")); } }
            cmd = rx.recv() => match cmd {
                None => return Ok(()),
                Some(Cmd::Req { op, args, reply }) => {
                    let id = next_id; next_id += 1;
                    pending.insert(id, reply);
                    if let Err(e) = sink.send(Message::Text(json!({"id":id,"op":op,"args":args}).to_string().into())).await {
                        break Err(e.into());
                    }
                }
                Some(Cmd::Ack(ids)) => {
                    if let Err(e) = sink.send(Message::Text(json!({"id":0,"op":"ack","args":{"ids":ids}}).to_string().into())).await {
                        break Err(e.into());
                    }
                }
            },
            msg = stream.next() => match msg {
                None => break Err(anyhow!("the hub closed the connection")),
                Some(Err(e)) => break Err(e.into()),
                Some(Ok(Message::Text(t))) => {
                    let v: Value = match serde_json::from_str(&t) { Ok(v) => v, Err(_) => continue };
                    match v["type"].as_str() {
                        Some("welcome") => { got_welcome = true; let _ = w_tx.send(Some(v["agent"].clone())); }
                        Some("event") => { let _ = ev_tx.send(v["msg"].clone()); }
                        Some("error") => break Err(anyhow!("{}", v["error"].as_str().unwrap_or("hub error"))),
                        Some("result") => {
                            if let Some(tx) = v["id"].as_u64().and_then(|id| pending.remove(&id)) {
                                let r = if v["ok"] == true { Ok(v["data"].clone()) }
                                        else { Err(anyhow!("{}", v["error"].as_str().unwrap_or("error"))) };
                                let _ = tx.send(r);
                            }
                        }
                        _ => {}
                    }
                }
                Some(Ok(Message::Close(_))) => break Err(anyhow!("the hub closed the connection")),
                Some(Ok(_)) => {}
            },
        }
    };
    for (_, tx) in pending.drain() {
        let _ = tx.send(Err(anyhow!("connection lost")));
    }
    result
}
