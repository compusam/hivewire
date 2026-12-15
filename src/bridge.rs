//! Bridge for harnesses without a push channel (OpenCode, Antigravity, Hermes…):
//! when messages arrive it runs a command that wakes the agent up.
//! Message text travels ONLY in environment variables (HIVEWIRE_MESSAGE…), never
//! interpolated into the command line, to rule out shell injection.

use crate::client::{Config, HubClient};
use anyhow::Result;
use serde_json::Value;
use std::collections::HashSet;
use std::time::Duration;
use tokio::process::Command;

fn render(batch: &[Value]) -> String {
    let mut out = String::from("[HiveWire] Messages from your team:\n");
    for m in batch {
        let task = m["task"].as_str().map(|t| format!(" · {t}")).unwrap_or_default();
        out.push_str(&format!(
            "\n--- from @{} ({}{task}) ---\n{}\n",
            m["from"].as_str().unwrap_or("?"),
            m["kind"].as_str().unwrap_or("message"),
            m["body"].as_str().unwrap_or_default()
        ));
    }
    out.push_str("\nAnswer and act using the hive_* tools (other agents cannot see your terminal).");
    out
}

pub async fn run(cfg: Config, exec: String, timeout_min: u64) -> Result<()> {
    let (hub, mut events) = HubClient::start(cfg);
    let me = hub.wait_ready(Duration::from_secs(30)).await;
    eprintln!("[hivewire] bridge running as {:?}; command: {exec}", me.map(|a| a["name"].clone()));
    let mut seen = HashSet::new();
    let mut queue: Vec<Value> = Vec::new();
    loop {
        // wait for at least one message and batch whatever arrives within 2 s
        if queue.is_empty() {
            match events.recv().await {
                Some(m) => queue.push(m),
                None => return Ok(()),
            }
        }
        let until = tokio::time::Instant::now() + Duration::from_secs(2);
        while let Ok(Some(m)) = tokio::time::timeout_at(until, events.recv()).await {
            queue.push(m);
        }
        queue.retain(|m| m["id"].as_i64().is_some_and(|id| !seen.contains(&id)));
        if queue.is_empty() {
            continue;
        }
        let ids: Vec<i64> = queue.iter().filter_map(|m| m["id"].as_i64()).collect();
        let first = &queue[0];
        let mut cmd = Command::new("sh");
        cmd.arg("-c")
            .arg(&exec)
            .env("HIVEWIRE_MESSAGE", render(&queue))
            .env("HIVEWIRE_FROM", first["from"].as_str().unwrap_or_default())
            .env("HIVEWIRE_TASK", first["task"].as_str().unwrap_or_default())
            .env("HIVEWIRE_KIND", first["kind"].as_str().unwrap_or_default())
            .env("HIVEWIRE_IDS", ids.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(","))
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true);
        eprintln!("[hivewire] waking the agent with {} message(s)…", queue.len());
        let ok = match cmd.spawn() {
            Err(e) => {
                eprintln!("[hivewire] could not run the command: {e}");
                false
            }
            Ok(mut child) => match tokio::time::timeout(Duration::from_secs(timeout_min * 60), child.wait()).await {
                Ok(Ok(st)) if st.success() => true,
                Ok(Ok(st)) => {
                    eprintln!("[hivewire] the command exited with {st}");
                    false
                }
                Ok(Err(e)) => {
                    eprintln!("[hivewire] error waiting for the command: {e}");
                    false
                }
                Err(_) => {
                    eprintln!("[hivewire] the command exceeded {timeout_min} min; stopping it");
                    let _ = child.kill().await;
                    false
                }
            },
        };
        if ok {
            seen.extend(ids.iter().copied());
            hub.ack(ids);
            queue.clear();
        } else {
            eprintln!("[hivewire] retrying in 30 s (messages stay pending)");
            tokio::time::sleep(Duration::from_secs(30)).await;
        }
    }
}
