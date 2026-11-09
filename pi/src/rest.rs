//! Ersatzweg: Messwerte direkt beim AMIS-Reader abholen (http://AMIS/rest),
//! solange per MQTT nichts kommt. Die AMIS-Firmware verbindet sich nach einem
//! Abbruch nicht immer neu mit dem Broker; so entstehen trotzdem keine Luecken.

use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow};
use serde_json::Value;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::mpsc,
    time::timeout,
};

use crate::db;

/// Einfache HTTP/1.0-Abfrage (kein chunked encoding, Verbindung wird danach geschlossen).
async fn fetch(host: &str) -> Result<Value> {
    let limit = Duration::from_secs(3);
    let mut s = timeout(limit, TcpStream::connect((host, 80)))
        .await
        .context("Zeitueberschreitung beim Verbinden")??;
    let req = format!("GET /rest HTTP/1.0\r\nHost: {host}\r\nConnection: close\r\n\r\n");
    s.write_all(req.as_bytes()).await?;
    // Der AMIS-Webserver schliesst die Verbindung nicht immer; deshalb nur so
    // viel lesen, wie Content-Length angibt.
    let body = timeout(limit, read_body(&mut s))
        .await
        .context("Zeitueberschreitung beim Lesen")??;
    Ok(serde_json::from_slice(&body)?)
}

async fn read_body(s: &mut TcpStream) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        let n = s.read(&mut chunk).await?;
        buf.extend_from_slice(chunk.get(..n).unwrap_or_default());
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(buf.get(..pos).unwrap_or_default()).to_lowercase();
            let len = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse::<usize>().ok());
            let body = buf.get(pos + 4..).unwrap_or_default();
            if len.is_some_and(|l| body.len() >= l) || (n == 0 && len.is_none()) {
                return Ok(body
                    .get(..len.unwrap_or(body.len()))
                    .unwrap_or(body)
                    .to_vec());
            }
        }
        if n == 0 {
            return Err(anyhow!("Verbindung vorzeitig beendet"));
        }
    }
}

/// Gemeinsame Uhr: wann kam zuletzt ein Messwert per MQTT?
#[derive(Clone)]
pub struct LastMqtt {
    start: Instant,
    ms: Arc<AtomicU64>,
}

impl LastMqtt {
    pub fn new() -> Self {
        Self {
            start: Instant::now(),
            ms: Arc::new(AtomicU64::new(0)),
        }
    }
    fn now_ms(&self) -> u64 {
        u64::try_from(self.start.elapsed().as_millis()).unwrap_or(u64::MAX)
    }
    pub fn touch(&self) {
        self.ms.store(self.now_ms(), Ordering::Relaxed);
    }
    fn quiet(&self) -> Duration {
        Duration::from_millis(
            self.now_ms()
                .saturating_sub(self.ms.load(Ordering::Relaxed)),
        )
    }
}

/// Fragt alle 0,5 s beim AMIS-Reader nach, sobald MQTT laenger als `after` still ist.
pub async fn poll(host: String, after: Duration, last: LastMqtt, tx: mpsc::Sender<db::Row>) {
    let mut active = false;
    let mut failing = false;
    let mut tick = tokio::time::interval(Duration::from_millis(500));
    loop {
        tick.tick().await;
        let quiet = last.quiet();
        if quiet < after {
            if active {
                println!("MQTT liefert wieder - Ersatzabfrage beendet");
                active = false;
            }
            continue;
        }
        if !active {
            println!(
                "Seit {} s nichts per MQTT - hole Werte direkt von http://{host}/rest",
                quiet.as_secs()
            );
            active = true;
        }
        match fetch(&host).await.map(|v| db::row_from_json(&v)) {
            Ok(Some(row)) => {
                if failing {
                    println!("AMIS-Reader per REST wieder erreichbar");
                    failing = false;
                }
                if tx.send(row).await.is_err() {
                    break;
                }
            }
            Ok(None) | Err(_) if failing => {}
            Ok(None) => {
                eprintln!("WARNUNG AMIS-Reader liefert per REST keine Messwerte");
                failing = true;
            }
            Err(e) => {
                eprintln!("WARNUNG AMIS-Reader per REST nicht erreichbar: {e}");
                failing = true;
            }
        }
    }
}
