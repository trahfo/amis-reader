//! Ersatzweg und Waechter fuer den AMIS-Reader.
//!
//! Die AMIS-Firmware verbindet sich nach einem Abbruch (z. B. WLAN-Stoerung)
//! nicht immer neu mit dem Broker. Dann
//!  1. holt der Logger die Werte direkt beim AMIS ab (http://AMIS/rest) und
//!  2. startet den AMIS neu, wenn MQTT laengere Zeit schweigt, der AMIS selbst
//!     aber erreichbar ist (hoechstens einmal je Sperrzeit).

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow};
use futures_util::SinkExt;
use serde_json::Value;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::mpsc,
    time::timeout,
};
use tokio_tungstenite::tungstenite::Message;

use crate::db;

/// Wartezeit je REST-Abfrage; Abfragen laufen ueberlappend, eine haengende
/// Abfrage verzoegert die naechste also nicht.
const FETCH_LIMIT: Duration = Duration::from_millis(1500);

/// Einfache HTTP/1.0-Abfrage von /rest.
async fn fetch(host: &str) -> Result<Value> {
    let mut s = timeout(FETCH_LIMIT, TcpStream::connect((host, 80)))
        .await
        .context("Zeitueberschreitung beim Verbinden")??;
    let req = format!("GET /rest HTTP/1.0\r\nHost: {host}\r\nConnection: close\r\n\r\n");
    s.write_all(req.as_bytes()).await?;
    // Der AMIS-Webserver schliesst die Verbindung nicht immer; deshalb nur so
    // viel lesen, wie Content-Length angibt.
    let body = timeout(FETCH_LIMIT, read_body(&mut s))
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

/// Startet den AMIS-Reader neu - wie der Knopf "Neustart" in seiner Weboberflaeche.
pub async fn restart_amis(host: &str) -> Result<()> {
    let url = format!("ws://{host}/ws");
    let (mut ws, _) = timeout(
        Duration::from_secs(5),
        tokio_tungstenite::connect_async(url),
    )
    .await
    .context("Zeitueberschreitung beim Verbinden")??;
    ws.send(Message::Text(r#"{"command":"restart"}"#.into()))
        .await?;
    // Antwort abwarten ist nicht noetig; der AMIS startet sofort neu
    timeout(Duration::from_secs(1), ws.close(None)).await.ok();
    Ok(())
}

/// Gemeinsamer Zustand zwischen MQTT-Teil und Waechter.
#[derive(Clone)]
pub struct Watch {
    start: Instant,
    last_mqtt_ms: Arc<AtomicU64>,
    broker_ok: Arc<AtomicBool>,
}

impl Watch {
    pub fn new() -> Self {
        Self {
            start: Instant::now(),
            last_mqtt_ms: Arc::new(AtomicU64::new(0)),
            broker_ok: Arc::new(AtomicBool::new(false)),
        }
    }
    fn now_ms(&self) -> u64 {
        u64::try_from(self.start.elapsed().as_millis()).unwrap_or(u64::MAX)
    }
    /// Ein Messwert ist per MQTT angekommen.
    pub fn mqtt_value(&self) {
        self.last_mqtt_ms.store(self.now_ms(), Ordering::Relaxed);
    }
    /// Ist der Logger mit dem Broker verbunden?
    pub fn set_broker(&self, ok: bool) {
        self.broker_ok.store(ok, Ordering::Relaxed);
    }
    fn quiet(&self) -> Duration {
        Duration::from_millis(
            self.now_ms()
                .saturating_sub(self.last_mqtt_ms.load(Ordering::Relaxed)),
        )
    }
}

pub struct Settings {
    pub host: String,
    /// ab so langer MQTT-Stille per REST abfragen
    pub fallback_after: Duration,
    /// ab so langer MQTT-Stille den AMIS neu starten (None = nie)
    pub restart_after: Option<Duration>,
    /// Mindestabstand zwischen zwei automatischen Neustarts
    pub restart_cooldown: Duration,
}

/// Neustart nur, wenn MQTT lange schweigt, der AMIS aber gerade per REST
/// antwortet (also im Netz ist), der Logger mit dem Broker verbunden ist
/// (sonst liegt der Fehler nicht beim AMIS) und die Sperrzeit abgelaufen ist.
fn should_restart(
    s: &Settings,
    quiet: Duration,
    rest_ok_ago: Option<Duration>,
    broker_ok: bool,
    since_restart: Option<Duration>,
) -> bool {
    let Some(after) = s.restart_after else {
        return false;
    };
    quiet >= after
        && rest_ok_ago.is_some_and(|d| d < Duration::from_secs(10))
        && broker_ok
        && since_restart.is_none_or(|d| d >= s.restart_cooldown)
}

/// Waechter: Ersatzabfrage per REST und automatischer Neustart des AMIS.
pub async fn watch(s: Settings, w: Watch, tx: mpsc::Sender<db::Row>) {
    let (res_tx, mut res_rx) = mpsc::channel::<Result<Value, String>>(32);
    let mut tick = tokio::time::interval(Duration::from_millis(400));
    let mut active = false;
    let mut failing = false;
    let mut n: u64 = 0;
    let mut rest_ok_at: Option<Instant> = None;
    let mut restarted_at: Option<Instant> = None;
    loop {
        tokio::select! {
            _ = tick.tick() => {
                let quiet = w.quiet();
                if quiet < s.fallback_after {
                    if active {
                        println!("MQTT liefert wieder - Ersatzabfrage beendet");
                        active = false;
                        failing = false;
                    }
                    continue;
                }
                if !active {
                    println!("Seit {} s nichts per MQTT - hole Werte direkt von http://{}/rest",
                        quiet.as_secs(), s.host);
                    active = true;
                }
                if should_restart(&s, quiet, rest_ok_at.map(|t| t.elapsed()),
                    w.broker_ok.load(Ordering::Relaxed), restarted_at.map(|t| t.elapsed()))
                {
                    println!("Seit {} s nichts per MQTT, AMIS-Reader aber erreichbar - starte ihn neu",
                        quiet.as_secs());
                    match restart_amis(&s.host).await {
                        Ok(()) => println!("Neustart-Befehl an den AMIS-Reader gesendet"),
                        Err(e) => eprintln!("WARNUNG Neustart des AMIS-Readers fehlgeschlagen: {e}"),
                    }
                    restarted_at = Some(Instant::now());
                }
                // nicht erreichbar: nur noch alle 2 s versuchen
                n += 1;
                if failing && !n.is_multiple_of(5) {
                    continue;
                }
                let (host, res_tx) = (s.host.clone(), res_tx.clone());
                tokio::spawn(async move {
                    let r = fetch(&host).await.map_err(|e| e.to_string());
                    res_tx.send(r).await.ok();
                });
            }
            Some(r) = res_rx.recv() => match r.map(|v| db::row_from_json(&v)) {
                Ok(Some(row)) => {
                    rest_ok_at = Some(Instant::now());
                    if failing {
                        println!("AMIS-Reader per REST wieder erreichbar");
                        failing = false;
                    }
                    if tx.send(row).await.is_err() {
                        break;
                    }
                }
                Ok(None) | Err(_) if failing || !active => {}
                Ok(None) => {
                    eprintln!("WARNUNG AMIS-Reader liefert per REST keine Messwerte");
                    failing = true;
                }
                Err(e) => {
                    eprintln!("WARNUNG AMIS-Reader per REST nicht erreichbar: {e}");
                    failing = true;
                }
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restart_rules() {
        let s = Settings {
            host: String::new(),
            fallback_after: Duration::from_secs(5),
            restart_after: Some(Duration::from_secs(120)),
            restart_cooldown: Duration::from_secs(1800),
        };
        let sec = Duration::from_secs;
        // MQTT erst 60 s still: noch kein Neustart
        assert!(!should_restart(&s, sec(60), Some(sec(1)), true, None));
        // 2 min still, AMIS antwortet, Broker ok: Neustart
        assert!(should_restart(&s, sec(120), Some(sec(1)), true, None));
        // AMIS antwortet auch per REST nicht (z. B. WLAN weg): kein Neustart
        assert!(!should_restart(&s, sec(300), None, true, None));
        assert!(!should_restart(&s, sec(300), Some(sec(60)), true, None));
        // Logger hat keine Verbindung zum Broker: Fehler liegt nicht beim AMIS
        assert!(!should_restart(&s, sec(300), Some(sec(1)), false, None));
        // vor 10 min schon neu gestartet: Sperrzeit abwarten
        assert!(!should_restart(
            &s,
            sec(300),
            Some(sec(1)),
            true,
            Some(sec(600))
        ));
        assert!(should_restart(
            &s,
            sec(300),
            Some(sec(1)),
            true,
            Some(sec(1800))
        ));
        // abgeschaltet
        let off = Settings {
            restart_after: None,
            ..s
        };
        assert!(!should_restart(&off, sec(9999), Some(sec(1)), true, None));
    }
}
