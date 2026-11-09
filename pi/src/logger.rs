//! Logger: empfaengt die Messwerte des AMIS-Readers per MQTT und speichert
//! sie in SQLite (eine Zeile pro Sekunde).
//!
//! Lueckenlos: feste Sitzung beim Broker (clean session = false, QoS 1) und
//! Bestaetigung (PUBACK) erst, NACHDEM die Werte in der Datenbank stehen.
//! Faellt der Logger aus, liefert der Broker alles Unbestaetigte nach.

use std::time::{Duration, Instant};

use anyhow::Result;
use rumqttc::{AsyncClient, Event, MqttOptions, Packet, Publish, QoS};
use tokio::{
    signal::unix::{SignalKind, signal},
    sync::mpsc,
};

use crate::{db, rest};

fn env(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_string())
}

struct Config {
    host: String,
    port: u16,
    user: Option<String>,
    password: String,
    topic: String,
    status_topic: String,
    flush: Duration,
    warn_after: Duration,
    /// AMIS-Reader fuer die Ersatzabfrage per REST (leer = aus)
    amis_host: String,
    fallback_after: Duration,
    /// AMIS neu starten nach so langer MQTT-Stille (0 = nie)
    restart_after: u64,
    restart_cooldown: Duration,
}

impl Config {
    fn from_env() -> Self {
        Self {
            host: env("MQTT_HOST", "127.0.0.1"),
            port: env("MQTT_PORT", "1883").parse().unwrap_or(1883),
            user: std::env::var("MQTT_USER").ok().filter(|u| !u.is_empty()),
            password: env("MQTT_PASSWORD", ""),
            topic: env("MQTT_TOPIC", "amis/zaehler"),
            status_topic: env("MQTT_STATUS_TOPIC", "amis/status"),
            flush: Duration::from_secs(env("FLUSH_SECONDS", "10").parse().unwrap_or(10)),
            warn_after: Duration::from_secs(env("WARN_AFTER", "60").parse().unwrap_or(60)),
            amis_host: env("AMIS_HOST", "10.0.0.99"),
            fallback_after: Duration::from_secs(env("FALLBACK_AFTER", "5").parse().unwrap_or(5)),
            restart_after: env("RESTART_AFTER", "120").parse().unwrap_or(120),
            restart_cooldown: Duration::from_secs(
                env("RESTART_COOLDOWN", "1800").parse().unwrap_or(1800),
            ),
        }
    }
}

/// Werte, die noch nicht in der Datenbank stehen, und die zugehoerigen
/// Nachrichten, die erst danach beim Broker bestaetigt werden.
struct Pending {
    rows: Vec<db::Row>,
    acks: Vec<Publish>,
}

/// Schreibt gesammelte Werte; bestaetigt sie danach beim Broker.
/// Bei Fehler (z. B. Datenbank gesperrt) bleibt alles fuer den naechsten Versuch.
async fn flush(con: &mut rusqlite::Connection, client: &AsyncClient, p: &mut Pending) {
    if p.rows.is_empty() && p.acks.is_empty() {
        return;
    }
    if !p.rows.is_empty() {
        if let Err(e) = db::insert_rows(con, &p.rows) {
            eprintln!("WARNUNG Schreiben fehlgeschlagen ({e}) - neuer Versuch spaeter");
            return;
        }
        p.rows.clear();
    }
    for publish in p.acks.drain(..) {
        if let Err(e) = client.ack(&publish).await {
            eprintln!("WARNUNG Bestaetigung an Broker fehlgeschlagen: {e}");
        }
    }
}

pub async fn run() -> Result<()> {
    let cfg = Config::from_env();
    let path = db::db_path();
    // kurze Wartezeit: blockiert sonst den MQTT-Empfang, waehrend amis-loeschen laeuft
    let mut con = db::connect(&path, Duration::from_secs(2))?;
    println!("Datenbank: {path}");

    let host = nix::unistd::gethostname()
        .map(|h| h.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "pi".into());
    let mut opts = MqttOptions::new(format!("amis-logger-{host}"), &cfg.host, cfg.port);
    opts.set_keep_alive(Duration::from_secs(30));
    opts.set_clean_session(false);
    opts.set_manual_acks(true);
    if let Some(user) = &cfg.user {
        opts.set_credentials(user, &cfg.password);
    }
    let (client, mut eventloop) = AsyncClient::new(opts, 1000);

    // MQTT-Verbindung in eigener Task; Ereignisse kommen ueber einen Kanal
    let (tx, mut rx) = mpsc::channel::<Result<Event, String>>(1000);
    tokio::spawn(async move {
        loop {
            let ev = eventloop.poll().await.map_err(|e| e.to_string());
            let failed = ev.is_err();
            if tx.send(ev).await.is_err() {
                break;
            }
            if failed {
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }
    });

    // Ersatzweg per REST, falls der AMIS-Reader nicht mehr per MQTT liefert
    // und Waechter, der ihn bei laengerer MQTT-Stille neu startet
    let watch = rest::Watch::new();
    watch.mqtt_value();
    let (rest_tx, mut rest_rx) = mpsc::channel::<db::Row>(100);
    if cfg.amis_host.is_empty() {
        drop(rest_tx);
    } else {
        let settings = rest::Settings {
            host: cfg.amis_host.clone(),
            fallback_after: cfg.fallback_after,
            restart_after: (cfg.restart_after > 0)
                .then_some(Duration::from_secs(cfg.restart_after)),
            restart_cooldown: cfg.restart_cooldown,
        };
        tokio::spawn(rest::watch(settings, watch.clone(), rest_tx));
    }

    let mut term = signal(SignalKind::terminate())?;
    let mut int = signal(SignalKind::interrupt())?;
    let mut tick = tokio::time::interval(cfg.flush);
    let mut pending = Pending {
        rows: Vec::new(),
        acks: Vec::new(),
    };
    let mut last_msg = Instant::now();
    let mut warned = false;
    let mut connected = true;

    loop {
        tokio::select! {
            ev = rx.recv() => match ev {
                Some(Ok(Event::Incoming(Packet::ConnAck(ack)))) => {
                    println!("Mit Broker {}:{} verbunden (Sitzung vorhanden: {})",
                        cfg.host, cfg.port, ack.session_present);
                    connected = true;
                    watch.set_broker(true);
                    client.subscribe(&cfg.topic, QoS::AtLeastOnce).await?;
                    client.subscribe(&cfg.status_topic, QoS::AtLeastOnce).await?;
                }
                Some(Ok(Event::Incoming(Packet::Publish(p)))) => {
                    let payload = String::from_utf8_lossy(&p.payload).into_owned();
                    if p.topic == cfg.status_topic {
                        println!("AMIS-Status: {payload}");
                    } else if let Some(row) = serde_json::from_str(&payload)
                        .ok()
                        .and_then(|v| db::row_from_json(&v))
                    {
                        last_msg = Instant::now();
                        watch.mqtt_value();
                        pending.rows.push(row);
                    } else {
                        eprintln!("WARNUNG Unbrauchbare Nachricht: {}",
                            payload.chars().take(200).collect::<String>());
                    }
                    pending.acks.push(p);
                    if pending.rows.len() >= 200 {
                        flush(&mut con, &client, &mut pending).await;
                    }
                }
                Some(Ok(_)) => {}
                Some(Err(e)) => {
                    if connected {
                        eprintln!("WARNUNG Verbindung zum Broker getrennt ({e}) - verbinde neu");
                        connected = false;
                    }
                    watch.set_broker(false);
                    // nach Neuverbindung liefert der Broker Unbestaetigtes erneut;
                    // alte Paket-Nummern duerfen nicht mehr bestaetigt werden
                    pending.acks.clear();
                }
                None => break,
            },
            Some(row) = rest_rx.recv() => {
                // doppelte Sekunden (MQTT und REST) verwirft die Datenbank
                last_msg = Instant::now();
                pending.rows.push(row);
            }
            _ = tick.tick() => {
                flush(&mut con, &client, &mut pending).await;
                let quiet = last_msg.elapsed();
                if quiet > cfg.warn_after && !warned {
                    eprintln!("WARNUNG Seit {} s keine Messwerte vom AMIS-Reader", quiet.as_secs());
                    warned = true;
                } else if quiet <= cfg.warn_after && warned {
                    println!("Messwerte kommen wieder an");
                    warned = false;
                }
            }
            _ = term.recv() => break,
            _ = int.recv() => break,
        }
    }

    flush(&mut con, &client, &mut pending).await;
    if let Err(e) = client.disconnect().await {
        eprintln!("WARNUNG Trennen: {e}");
    }
    // der MQTT-Task braucht einen Moment, um Bestaetigungen und Trennung zu senden
    tokio::time::sleep(Duration::from_millis(500)).await;
    println!("Beendet");
    Ok(())
}
