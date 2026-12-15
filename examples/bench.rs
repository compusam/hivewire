//! HiveWire benchmark: measures the hub with the same wire protocol real agents use.
//!
//!   cargo run --release --example bench -- --url ws://127.0.0.1:7799/ws --tokens tokens.txt
//!
//! `tokens.txt` holds one `name token` pair per line for agents of ONE project
//! (the first two are used for 1:1 latency; see `bench/run.sh`).
//! Every message is a real `send`: authenticated, written to SQLite (WAL) and
//! pushed to the recipient's open socket. Times include all of that.

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, mpsc, oneshot};
use tokio_tungstenite::{connect_async_with_config, tungstenite::Message};

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>>;

struct Agent {
    name: String,
    out: mpsc::UnboundedSender<String>,
    pending: Pending,
    next: AtomicU64,
    events: Mutex<mpsc::UnboundedReceiver<Value>>,
}

impl Agent {
    async fn connect(url: &str, name: &str, token: &str) -> anyhow::Result<Arc<Agent>> {
        let (ws, _) = connect_async_with_config(url, None, true).await?;
        let (mut sink, mut stream) = ws.split();
        sink.send(Message::Text(json!({"op":"hello","token":token}).to_string().into())).await?;
        let first = stream.next().await.ok_or_else(|| anyhow::anyhow!("closed"))??;
        let v: Value = serde_json::from_str(first.to_text()?)?;
        anyhow::ensure!(v["type"] == "welcome", "no welcome for {name}: {v}");

        let (out, mut out_rx) = mpsc::unbounded_channel::<String>();
        tokio::spawn(async move {
            while let Some(t) = out_rx.recv().await {
                if sink.send(Message::Text(t.into())).await.is_err() {
                    break;
                }
            }
        });
        let pending: Pending = Arc::default();
        let (ev_tx, ev_rx) = mpsc::unbounded_channel();
        let p2 = pending.clone();
        tokio::spawn(async move {
            while let Some(Ok(m)) = stream.next().await {
                let Ok(t) = m.to_text() else { continue };
                let Ok(v) = serde_json::from_str::<Value>(t) else { continue };
                match v["type"].as_str() {
                    Some("result") => {
                        if let Some(id) = v["id"].as_u64() {
                            if let Some(tx) = p2.lock().await.remove(&id) {
                                let _ = tx.send(v);
                            }
                        }
                    }
                    Some("event") => {
                        let _ = ev_tx.send(v);
                    }
                    _ => {}
                }
            }
        });
        Ok(Arc::new(Agent { name: name.into(), out, pending, next: AtomicU64::new(1), events: Mutex::new(ev_rx) }))
    }

    async fn call(&self, op: &str, args: Value) -> anyhow::Result<Value> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id, tx);
        self.out.send(json!({"id":id,"op":op,"args":args}).to_string())?;
        let v = tokio::time::timeout(Duration::from_secs(30), rx).await??;
        anyhow::ensure!(v["ok"] == true, "{op} failed: {}", v["error"]);
        Ok(v["data"].clone())
    }

    /// Fire a request without waiting for its result (pipelining).
    fn fire(&self, op: &str, args: Value) {
        let id = 1_000_000_000 + self.next.fetch_add(1, Ordering::Relaxed);
        let _ = self.out.send(json!({"id":id,"op":op,"args":args}).to_string());
    }

    async fn next_event(&self) -> anyhow::Result<Value> {
        let mut rx = self.events.lock().await;
        Ok(tokio::time::timeout(Duration::from_secs(30), rx.recv()).await?.ok_or_else(|| anyhow::anyhow!("closed"))?)
    }

    /// Next event of kind `turn`, acking everything on the way (status notes are skipped).
    async fn next_turn(&self) -> anyhow::Result<Value> {
        loop {
            let ev = self.next_event().await?;
            self.ack(&ev).await;
            if ev["msg"]["kind"] == "turn" {
                return Ok(ev);
            }
        }
    }

    async fn ack(&self, ev: &Value) {
        if let Some(id) = ev["msg"]["id"].as_i64() {
            self.fire("ack", json!({"ids":[id]}));
        }
    }

    async fn drain(&self) {
        let mut rx = self.events.lock().await;
        while let Ok(Some(_)) = tokio::time::timeout(Duration::from_millis(300), rx.recv()).await {}
    }
}

fn pct(v: &mut [f64], p: f64) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[((v.len() as f64 - 1.0) * p).round() as usize]
}

fn report(label: &str, mut us: Vec<f64>) -> Value {
    let n = us.len();
    let mean = us.iter().sum::<f64>() / n as f64;
    let (p50, p95, p99) = (pct(&mut us, 0.50), pct(&mut us, 0.95), pct(&mut us, 0.99));
    println!("  {label:<38} n={n:<6} p50 {:>8.3} ms   p95 {:>8.3} ms   p99 {:>8.3} ms", p50 / 1e3, p95 / 1e3, p99 / 1e3);
    json!({"name":label,"n":n,"mean_ms":mean/1e3,"p50_ms":p50/1e3,"p95_ms":p95/1e3,"p99_ms":p99/1e3})
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let get = |k: &str, d: &str| args.iter().position(|a| a == k).and_then(|i| args.get(i + 1)).cloned().unwrap_or(d.into());
    let url = get("--url", "ws://127.0.0.1:7799/ws");
    let tokens = std::fs::read_to_string(get("--tokens", "tokens.txt"))?;
    let rounds: usize = get("--rounds", "2000").parse()?;
    let burst: usize = get("--burst", "20000").parse()?;
    let json_out = get("--json", "");

    let pairs: Vec<(String, String)> = tokens
        .lines()
        .filter_map(|l| l.split_once(' ').map(|(a, b)| (a.to_string(), b.trim().to_string())))
        .collect();
    anyhow::ensure!(pairs.len() >= 4, "need at least 4 agents (ceo, dev, qa + extras)");

    // ---- connect everyone (measure handshake) ----
    let mut conn_us = vec![];
    let t_all = Instant::now();
    let mut agents = vec![];
    for (n, t) in &pairs {
        let t0 = Instant::now();
        agents.push(Agent::connect(&url, n, t).await?);
        conn_us.push(t0.elapsed().as_secs_f64() * 1e6);
    }
    let connect_total = t_all.elapsed();
    let (ceo, dev, qa) = (agents[0].clone(), agents[1].clone(), agents[2].clone());
    for a in &agents {
        a.drain().await;
    }
    println!("\nHiveWire bench — {} agents connected in {:.1} ms", agents.len(), connect_total.as_secs_f64() * 1e3);
    let mut results = vec![report("connect + auth (WebSocket hello)", conn_us)];

    // ---- 1:1 delivery latency: dev sends, ceo receives the push ----
    let mut one = vec![];
    for i in 0..rounds {
        let t0 = Instant::now();
        dev.fire("send", json!({"to": ceo.name, "message": format!("ping {i}")}));
        let ev = ceo.next_event().await?;
        one.push(t0.elapsed().as_secs_f64() * 1e6);
        ceo.ack(&ev).await;
    }
    results.push(report("agent → agent push (persisted)", one));

    // ---- round trip: dev asks, ceo answers, dev gets the answer ----
    let mut rtt = vec![];
    for i in 0..rounds / 2 {
        let t0 = Instant::now();
        dev.fire("send", json!({"to": ceo.name, "message": format!("question {i}")}));
        let ev = ceo.next_event().await?;
        ceo.ack(&ev).await;
        ceo.fire("send", json!({"to": dev.name, "message": "answer"}));
        let ev = dev.next_event().await?;
        dev.ack(&ev).await;
        rtt.push(t0.elapsed().as_secs_f64() * 1e6);
    }
    results.push(report("question → answer round trip", rtt));

    // ---- full agentic loop: create → take → submit → verdict → close ----
    let mut loop_us = vec![];
    let loops = (rounds / 10).max(50);
    for i in 0..loops {
        let t0 = Instant::now();
        let d = ceo.call("task_create", json!({"title":format!("bench {i}"),"goal":"g","criteria":["c"],"assign_to":dev.name})).await?;
        let task = d["task"].as_str().map(str::to_string).unwrap_or_else(|| d["id"].to_string());
        dev.next_turn().await?; // 🟢 new task
        dev.call("task_take", json!({"task": task})).await?;
        dev.call("task_done", json!({"task": task, "summary":"done","commit":"abc123"})).await?;
        qa.next_turn().await?; // 🔎 ready for QA
        qa.call("task_verdict", json!({"task": task, "approved": true, "evidence":"tests pass"})).await?;
        // ceo gets ✅ (and the dev may get status notes); wait for the ceo's turn
        ceo.next_turn().await?; // ✅ approved
        ceo.call("task_close", json!({"task": task, "note":"merged"})).await?;
        loop_us.push(t0.elapsed().as_secs_f64() * 1e6);
    }
    results.push(report("full task loop (lead→dev→QA→lead, 5 hops)", loop_us));
    for a in &agents {
        a.drain().await;
    }

    // ---- fan-out: lead broadcasts to all, time until the last agent has it ----
    let mut fan = vec![];
    for i in 0..100 {
        let t0 = Instant::now();
        ceo.fire("send", json!({"to":"all","message":format!("standup {i}")}));
        let mut hs = vec![];
        for a in agents.iter().skip(1).cloned() {
            hs.push(tokio::spawn(async move {
                let ev = a.next_event().await;
                if let Ok(ev) = &ev {
                    a.ack(ev).await;
                }
                ev.is_ok()
            }));
        }
        for h in hs {
            anyhow::ensure!(h.await?, "fan-out lost a message");
        }
        fan.push(t0.elapsed().as_secs_f64() * 1e6);
    }
    results.push(report(&format!("broadcast to {} agents (last one)", agents.len() - 1), fan));

    // ---- throughput: every agent except the ceo blasts messages at the ceo ----
    let senders: Vec<_> = agents.iter().skip(1).cloned().collect();
    let per = burst / senders.len();
    let total = per * senders.len();
    let recv = {
        let ceo = ceo.clone();
        tokio::spawn(async move {
            let mut got = 0usize;
            let mut ids = vec![];
            while got < total {
                let Ok(ev) = ceo.next_event().await else { break };
                got += 1;
                if let Some(id) = ev["msg"]["id"].as_i64() {
                    ids.push(id);
                }
                if ids.len() == 500 {
                    ceo.fire("ack", json!({"ids": ids}));
                    ids = vec![];
                }
            }
            got
        })
    };
    let t0 = Instant::now();
    for s in &senders {
        for i in 0..per {
            s.fire("send", json!({"to": ceo.name, "message": format!("load {i}")}));
        }
    }
    let got = recv.await?;
    let secs = t0.elapsed().as_secs_f64();
    let mps = got as f64 / secs;
    println!("  {:<38} {got} msgs from {} senders in {secs:.2} s  →  {mps:.0} msg/s", "sustained throughput (persisted)", senders.len());
    results.push(json!({"name":"throughput","messages":got,"senders":senders.len(),"seconds":secs,"msg_per_s":mps}));

    if !json_out.is_empty() {
        std::fs::write(&json_out, serde_json::to_string_pretty(&json!({"agents": agents.len(), "results": results}))?)?;
    }
    Ok(())
}
