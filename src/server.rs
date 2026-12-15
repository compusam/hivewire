//! Hub server: WebSocket on /ws, bound to 127.0.0.1 (reached through an SSH tunnel).

use crate::db::{Agent, Outgoing, Store};
use anyhow::Result;
use axum::{
    extract::{ws::Message, ws::WebSocket, State, WebSocketUpgrade},
    response::IntoResponse,
    routing::get,
    Router,
};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};

type Key = (String, String); // (project, agent)

pub struct Hub {
    store: Mutex<Store>,
    online: Mutex<HashMap<Key, Vec<(u64, UnboundedSender<String>)>>>,
    next_conn: AtomicU64,
}

impl Hub {
    fn deliver(&self, outs: Vec<Outgoing>) {
        let online = self.online.lock().unwrap();
        for o in outs {
            let text = o.event.to_string();
            for r in &o.recipients {
                if let Some(conns) = online.get(&(o.project.clone(), r.clone())) {
                    for (_, tx) in conns {
                        let _ = tx.send(text.clone());
                    }
                }
            }
        }
    }

    fn who(&self, a: &Agent) -> Result<Value> {
        let agents = self.store.lock().unwrap().list_agents()?;
        let online = self.online.lock().unwrap();
        Ok(Value::Array(
            agents
                .into_iter()
                .filter(|(p, _, _)| *p == a.project)
                .map(|(p, n, r)| {
                    let on = online.get(&(p, n.clone())).is_some_and(|c| !c.is_empty());
                    json!({"agent": n, "role": r, "online": on, "you": n == a.name})
                })
                .collect(),
        ))
    }

    fn dispatch(&self, a: &Agent, op: &str, args: &Value) -> Result<Value> {
        let st = || self.store.lock().unwrap();
        let (data, outs) = match op {
            "who" => (self.who(a)?, vec![]),
            "board" => (st().board(a, args)?, vec![]),
            "history" => (st().history(a, args)?, vec![]),
            "pending" => (Value::Array(st().pending(a)?), vec![]),
            "inbox" => {
                let s = st();
                let p = s.pending(a)?;
                let ids: Vec<i64> = p.iter().filter_map(|e| e["msg"]["id"].as_i64()).collect();
                s.ack(a, &ids)?;
                (Value::Array(p.into_iter().map(|e| e["msg"].clone()).collect()), vec![])
            }
            "ack" => {
                let ids: Vec<i64> = args["ids"].as_array().map(|v| v.iter().filter_map(Value::as_i64).collect()).unwrap_or_default();
                (json!({"acked": st().ack(a, &ids)?}), vec![])
            }
            "send" => st().send(a, args)?,
            "task_create" => st().task_create(a, args)?,
            "task_take" => st().task_take(a, args)?,
            "task_done" => st().task_done(a, args)?,
            "task_verdict" => st().task_verdict(a, args)?,
            "task_close" => st().task_close(a, args)?,
            "reserve" => (st().reserve(a, args)?, vec![]),
            "release" => (st().release(a, args)?, vec![]),
            other => anyhow::bail!("unknown operation: {other}"),
        };
        self.deliver(outs);
        Ok(data)
    }
}

async fn ws_handler(ws: WebSocketUpgrade, State(hub): State<Arc<Hub>>) -> impl IntoResponse {
    ws.max_message_size(256 * 1024).on_upgrade(move |socket| handle(socket, hub))
}

async fn handle(socket: WebSocket, hub: Arc<Hub>) {
    let (mut sink, mut stream) = socket.split();
    let (tx, mut rx) = unbounded_channel::<String>();
    let writer = tokio::spawn(async move {
        while let Some(text) = rx.recv().await {
            if sink.send(Message::Text(text.into())).await.is_err() {
                break;
            }
        }
        let _ = sink.close().await;
    });

    // 1) hello with token, within 10 s
    let hello = tokio::time::timeout(Duration::from_secs(10), stream.next()).await;
    let token = match hello {
        Ok(Some(Ok(Message::Text(t)))) => serde_json::from_str::<Value>(&t)
            .ok()
            .filter(|v| v["op"] == "hello")
            .and_then(|v| v["token"].as_str().map(str::to_string)),
        _ => None,
    };
    let agent = token.and_then(|t| hub.store.lock().unwrap().auth(&t).ok().flatten());
    let Some(agent) = agent else {
        let _ = tx.send(json!({"type":"error","error":"invalid token or missing hello"}).to_string());
        drop(tx);
        let _ = writer.await;
        return;
    };

    let conn_id = hub.next_conn.fetch_add(1, Ordering::Relaxed);
    let key = (agent.project.clone(), agent.name.clone());
    hub.online.lock().unwrap().entry(key.clone()).or_default().push((conn_id, tx.clone()));
    eprintln!("[hivewire] connected {}/{} ({}) conn={conn_id}", agent.project, agent.name, agent.role);

    let _ = tx.send(json!({"type":"welcome","agent":{"project":agent.project,"name":agent.name,"role":agent.role}}).to_string());
    if let Ok(pend) = hub.store.lock().unwrap().pending(&agent) {
        for e in pend {
            let _ = tx.send(e.to_string());
        }
    }

    // 2) requests
    while let Some(Ok(msg)) = stream.next().await {
        let Message::Text(text) = msg else {
            if matches!(msg, Message::Close(_)) {
                break;
            }
            continue;
        };
        let req: Value = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(e) => {
                let _ = tx.send(json!({"type":"result","id":null,"ok":false,"error":format!("invalid JSON: {e}")}).to_string());
                continue;
            }
        };
        let id = req["id"].clone();
        let op = req["op"].as_str().unwrap_or_default();
        let args = req.get("args").cloned().unwrap_or(json!({}));
        let reply = match hub.dispatch(&agent, op, &args) {
            Ok(data) => json!({"type":"result","id":id,"ok":true,"data":data}),
            Err(e) => json!({"type":"result","id":id,"ok":false,"error":e.to_string()}),
        };
        let _ = tx.send(reply.to_string());
    }

    if let Some(v) = hub.online.lock().unwrap().get_mut(&key) {
        v.retain(|(id, _)| *id != conn_id);
    }
    eprintln!("[hivewire] disconnected {}/{} conn={conn_id}", agent.project, agent.name);
    drop(tx);
    writer.abort();
}

pub async fn run(bind: &str, db: &str, max_bounces: i64) -> Result<()> {
    if !bind.starts_with("127.") && !bind.starts_with("[::1]") && !bind.starts_with("localhost") {
        eprintln!("[hivewire] WARNING: listening on {bind}; the hub is meant to sit on 127.0.0.1 behind an SSH tunnel");
    }
    let hub = Arc::new(Hub {
        store: Mutex::new(Store::open(db, max_bounces)?),
        online: Mutex::new(HashMap::new()),
        next_conn: AtomicU64::new(1),
    });
    let app = Router::new()
        .route("/ws", get(ws_handler))
        .route("/health", get(|| async { "ok" }))
        .with_state(hub);
    // TCP_NODELAY: messages are small and latency-bound; don't let Nagle batch them.
    let listener = axum::serve::ListenerExt::tap_io(tokio::net::TcpListener::bind(bind).await?, |tcp| {
        let _ = tcp.set_nodelay(true);
    });
    eprintln!("[hivewire] hub listening on {bind} (db: {db})");
    axum::serve(listener, app).await?;
    Ok(())
}
