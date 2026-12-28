//! A small Chrome DevTools Protocol client over one WebSocket (from cloud-browser's sidecar).
//! It never sends `Runtime.enable`; `Runtime.evaluate` works without it.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value>>>>>;

pub struct Cdp {
    out: mpsc::UnboundedSender<Message>,
    pending: Pending,
    next_id: AtomicU64,
    /// Set when the socket ends (Chrome exited), so calls fail at once instead of timing out.
    closed: Arc<AtomicBool>,
    /// Events (messages without an id), for whoever subscribed; dropped when nobody did.
    events: broadcast::Sender<Value>,
}

/// Removes a call's reply slot however the call ends, including when its future is dropped.
struct Forget<'a>(&'a Pending, u64);

impl Drop for Forget<'_> {
    fn drop(&mut self) {
        self.0.lock().unwrap().remove(&self.1);
    }
}

impl Cdp {
    pub async fn connect(url: &str) -> Result<Arc<Self>> {
        let (ws, _) = tokio_tungstenite::connect_async(url).await?;
        let (mut sink, mut stream) = ws.split();
        let (out, mut out_rx) = mpsc::unbounded_channel::<Message>();
        let pending: Pending = Arc::default();
        let closed: Arc<AtomicBool> = Arc::default();
        tokio::spawn(async move {
            while let Some(msg) = out_rx.recv().await {
                if sink.send(msg).await.is_err() {
                    break;
                }
            }
        });
        let (events, _) = broadcast::channel(1024);
        let (p, c, ev) = (pending.clone(), closed.clone(), events.clone());
        tokio::spawn(async move {
            while let Some(Ok(msg)) = stream.next().await {
                let Message::Text(text) = msg else { continue };
                let Ok(v) = serde_json::from_str::<Value>(&text) else { continue };
                let Some(id) = v.get("id").and_then(Value::as_u64) else {
                    let _ = ev.send(v); // an event; an error only means nobody listens
                    continue;
                };
                let tx = p.lock().unwrap().remove(&id);
                if let Some(tx) = tx {
                    let _ = tx.send(match v.get("error") {
                        Some(err) => Err(anyhow!("CDP error: {err}")),
                        None => Ok(v.get("result").cloned().unwrap_or(Value::Null)),
                    });
                }
            }
            c.store(true, Ordering::SeqCst);
            for (_, tx) in p.lock().unwrap().drain() {
                let _ = tx.send(Err(anyhow!("CDP connection closed")));
            }
        });
        Ok(Arc::new(Cdp { out, pending, next_id: AtomicU64::new(1), closed, events }))
    }

    /// Events from now on. Subscribe before the call that makes Chrome send them.
    pub fn events(&self) -> broadcast::Receiver<Value> {
        self.events.subscribe()
    }

    pub async fn call(&self, method: &str, params: Value, session: Option<&str>) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut msg = json!({ "id": id, "method": method, "params": params });
        if let Some(s) = session {
            msg["sessionId"] = json!(s);
        }
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, tx);
        let _forget = Forget(&self.pending, id);
        // Checked after inserting: the reader sets `closed` before draining, so no call can wait
        // on a connection that is already gone.
        if self.closed.load(Ordering::SeqCst) {
            bail!("CDP connection closed (Chrome exited?)");
        }
        self.out.send(Message::text(msg.to_string()))?;
        let reply = tokio::time::timeout(Duration::from_secs(20), rx).await;
        reply.map_err(|_| anyhow!("CDP {method} got no answer in 20 s"))?.map_err(|_| anyhow!("CDP connection closed"))?
    }

    /// Page targets (tabs) as `Target.getTargets` reports them.
    pub async fn pages(&self) -> Result<Vec<Value>> {
        let t = self.call("Target.getTargets", json!({}), None).await?;
        Ok(t["targetInfos"].as_array().into_iter().flatten().filter(|t| t["type"] == "page").cloned().collect())
    }

    /// Evaluates `expr` in a tab's main world and returns its value, giving up after `limit`.
    /// The limit is applied inside, so the tab is always detached again: a session left attached
    /// would count as an agent and keep the browser from idling out.
    ///
    /// Runs in its own task, so a caller that is dropped (a cancelled request or loop) can't stop it
    /// between attach and detach.
    pub async fn eval(self: &Arc<Self>, target_id: &str, expr: &str, limit: Duration) -> Result<Value> {
        let (me, t, e) = (self.clone(), target_id.to_string(), expr.to_string());
        tokio::spawn(async move { me.eval_attached(&t, &e, limit).await }).await?
    }

    async fn eval_attached(&self, target_id: &str, expr: &str, limit: Duration) -> Result<Value> {
        let a = self.call("Target.attachToTarget", json!({ "targetId": target_id, "flatten": true }), None).await?;
        let session = a["sessionId"].as_str().context("no session id")?.to_string();
        let r = tokio::time::timeout(
            limit,
            self.call("Runtime.evaluate", json!({ "expression": expr, "returnByValue": true }), Some(&session)),
        )
        .await;
        let _ = self.call("Target.detachFromTarget", json!({ "sessionId": session }), None).await;
        Ok(r.map_err(|_| anyhow!("tab did not answer in {limit:?}"))??["result"]["value"].clone())
    }
}
