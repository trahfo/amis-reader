//! PV-Leistung des Wechselrichters aus der SolaX-Cloud (nur fuer das
//! Saldo-Diagramm, keine eigene API-Adresse).
//!
//! - abgefragt wird nur zwischen Sonnenauf- und -untergang (Zeiten taeglich
//!   von api.sunrise-sunset.org fuer den Standort `PV_LAT`/`PV_LON`)
//! - die Cloud bekommt alle 5 Minuten einen neuen Wert; `uploadTime` der
//!   ersten Antwort + 5 min + 10 s Reserve ergibt den Takt, danach alle 5 min
//! - gemerkt wird nur der laufende Tag (im Speicher und in `PV_FILE`, damit
//!   ein Neustart der API die Werte von heute nicht verliert)
//!
//! Zeitbasis wie beim AMIS: Ortszeit als Sekunden seit 1970 ("als waere es UTC").

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Local, NaiveDate, NaiveDateTime};
use serde_json::{Value, json};
use tokio::{process::Command, time::sleep};

/// Takt der SolaX-Cloud und Reserve nach dem erwarteten neuen Wert
const TAKT: i64 = 300;
const RESERVE: i64 = 10;
/// wenn die Sonnenzeiten nicht abrufbar sind
const ERSATZ_AUF: i64 = 6 * 3600;
const ERSATZ_UNTER: i64 = 18 * 3600;

/// Werte des laufenden Tages: `[Sekunde des Tages, AC W, DC1 W, DC2 W, Ertrag heute Wh]`
#[derive(Default)]
pub struct PvTag {
    pub tag: Option<NaiveDate>,
    pub punkte: Vec<[i64; 5]>,
}

pub type Shared = Arc<Mutex<PvTag>>;

pub struct Settings {
    token: String,
    sn: String,
    lat: String,
    lon: String,
    file: String,
}

impl Settings {
    /// None, wenn `SOLAX_TOKEN` oder `SOLAX_SN` fehlen (dann keine PV-Werte)
    pub fn from_env() -> Option<Self> {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
        Some(Self {
            token: var("SOLAX_TOKEN")?,
            sn: var("SOLAX_SN")?,
            // 4522 Sierning
            lat: var("PV_LAT").unwrap_or_else(|| "48.044".into()),
            lon: var("PV_LON").unwrap_or_else(|| "14.310".into()),
            file: var("PV_FILE").unwrap_or_else(|| "/home/pi/amis/pv-heute.json".into()),
        })
    }
}

/// jetzt als Ortszeit-Sekunden ("als waere es UTC")
fn now_ts() -> i64 {
    Local::now().naive_local().and_utc().timestamp()
}

fn day_of(ts: i64) -> NaiveDate {
    DateTime::from_timestamp(ts, 0).map_or_else(|| Local::now().date_naive(), |d| d.date_naive())
}

fn day_start(day: NaiveDate) -> i64 {
    day.and_hms_opt(0, 0, 0).map_or(0, |d| d.and_utc().timestamp())
}

async fn curl(url: &str) -> Result<Value> {
    let out = Command::new("curl")
        .args(["-s", "-m", "20", url])
        .output()
        .await
        .context("curl starten")?;
    if !out.status.success() {
        bail!("curl Fehler {:?}", out.status.code());
    }
    serde_json::from_slice(&out.stdout).context("Antwort ist kein JSON")
}

/// Sonnenauf- und -untergang als Ortszeit-Sekunden
async fn sun_times(s: &Settings, day: NaiveDate) -> Result<(i64, i64)> {
    let url = format!(
        "https://api.sunrise-sunset.org/json?lat={}&lng={}&formatted=0&date={day}",
        s.lat, s.lon
    );
    let v = curl(&url).await?;
    let t = |k: &str| -> Result<i64> {
        let txt = v
            .pointer(&format!("/results/{k}"))
            .and_then(Value::as_str)
            .with_context(|| format!("{k} fehlt"))?;
        Ok(DateTime::parse_from_rfc3339(txt)?
            .with_timezone(&Local)
            .naive_local()
            .and_utc()
            .timestamp())
    };
    Ok((t("sunrise")?, t("sunset")?))
}

/// ein Messwert der Cloud: (uploadTime, AC W, DC1 W, DC2 W, Ertrag heute Wh)
type Wert = (i64, i64, i64, i64, i64);

fn parse_realtime(v: &Value) -> Result<Wert> {
    if v.get("success").and_then(Value::as_bool) != Some(true) {
        bail!("SolaX: {}", v.get("exception").unwrap_or(&Value::Null));
    }
    let r = v.get("result").context("result fehlt")?;
    let up = r.get("uploadTime").and_then(Value::as_str).context("uploadTime fehlt")?;
    let up = NaiveDateTime::parse_from_str(up, "%Y-%m-%d %H:%M:%S")?.and_utc().timestamp();
    #[allow(clippy::cast_possible_truncation)]
    let w = |k: &str, f: f64| (r.get(k).and_then(Value::as_f64).unwrap_or(0.0) * f).round() as i64;
    Ok((up, w("acpower", 1.0), w("powerdc1", 1.0), w("powerdc2", 1.0), w("yieldtoday", 1000.0)))
}

fn load(s: &Settings, pv: &Shared) {
    let Ok(txt) = std::fs::read_to_string(&s.file) else { return };
    let Ok(v) = serde_json::from_str::<Value>(&txt) else { return };
    let tag = v.get("tag").and_then(Value::as_str).and_then(|t| t.parse().ok());
    if tag != Some(day_of(now_ts())) {
        return;
    }
    let punkte = v
        .get("punkte")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|p| {
                    let p = p.as_array()?;
                    let n = |i: usize| p.get(i).and_then(Value::as_i64);
                    Some([n(0)?, n(1)?, n(2)?, n(3)?, n(4)?])
                })
                .collect()
        })
        .unwrap_or_default();
    let mut g = pv.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    g.tag = tag;
    g.punkte = punkte;
}

fn save(s: &Settings, g: &PvTag) {
    let v = json!({ "tag": g.tag.map(|t| t.to_string()), "punkte": g.punkte });
    let tmp = format!("{}.neu", s.file);
    if std::fs::write(&tmp, v.to_string()).and_then(|()| std::fs::rename(&tmp, &s.file)).is_err() {
        eprintln!("PV: {} nicht schreibbar", s.file);
    }
}

/// neuen Wert merken; true, wenn er neu war
fn add(s: &Settings, pv: &Shared, (up, ac, dc1, dc2, ertrag): Wert) -> bool {
    let day = day_of(up);
    if day != day_of(now_ts()) {
        return false; // alter Wert vom Vortag
    }
    let mut g = pv.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if g.tag != Some(day) {
        g.tag = Some(day);
        g.punkte.clear();
    }
    let sek = up - day_start(day);
    if g.punkte.last().is_some_and(|p| p[0] >= sek) {
        return false;
    }
    g.punkte.push([sek, ac, dc1, dc2, ertrag]);
    save(s, &g);
    true
}

async fn sleep_until(ts: i64) {
    let d = ts - now_ts();
    if d > 0 {
        #[allow(clippy::cast_sign_loss)]
        sleep(Duration::from_secs(d as u64)).await;
    }
}

pub async fn run(s: Settings, pv: Shared) {
    load(&s, &pv);
    let url = format!(
        "https://www.solaxcloud.com/proxyApp/proxy/api/getRealtimeInfo.do?tokenId={}&sn={}",
        s.token, s.sn
    );
    let mut sun: Option<(NaiveDate, i64, i64)> = None;
    let mut next: Option<i64> = None; // naechste Abfrage im 5-min-Takt
    let mut stale = 0; // Abfragen ohne neuen Wert hintereinander
    loop {
        let now = now_ts();
        let today = day_of(now);
        if sun.is_none_or(|(d, _, _)| d != today) {
            let (auf, unter) = match sun_times(&s, today).await {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("PV: Sonnenzeiten nicht abrufbar ({e:#}), nehme 06:00-18:00");
                    (day_start(today) + ERSATZ_AUF, day_start(today) + ERSATZ_UNTER)
                }
            };
            let hm = |t: i64| DateTime::from_timestamp(t, 0).map(|d| d.format("%H:%M").to_string());
            println!("PV {today}: Abfrage von {:?} bis {:?}", hm(auf), hm(unter));
            sun = Some((today, auf, unter));
            next = None;
        }
        let Some((_, auf, unter)) = sun else { continue };
        if now < auf {
            sleep_until(auf).await;
            continue;
        }
        if now >= unter {
            // bis kurz nach Mitternacht schlafen, dann neue Sonnenzeiten
            sleep_until(day_start(today) + 86_400 + 60).await;
            continue;
        }
        if let Some(n) = next {
            sleep_until(n.min(unter)).await;
            if now_ts() >= unter {
                continue;
            }
        }
        match curl(&url).await.and_then(|v| parse_realtime(&v)) {
            Ok(wert) => {
                let up = wert.0;
                let jetzt = now_ts();
                let n = if add(&s, &pv, wert) {
                    // neuer Wert: der naechste kommt 5 min spaeter, plus 10 s Reserve
                    stale = 0;
                    up + TAKT + RESERVE
                } else if up + TAKT + RESERVE > jetzt {
                    // Wert schon bekannt (z. B. nach Neustart), der naechste ist noch nicht faellig
                    stale = 0;
                    up + TAKT + RESERVE
                } else {
                    // noch kein neuer Wert: bis zu 3x nach 30 s nachfragen, dann alle 5 min
                    stale += 1;
                    jetzt + if stale <= 3 { 30 } else { TAKT }
                };
                // uploadTime liegt weit zurueck (Wechselrichter aus): alle 5 min
                next = Some(if n <= jetzt { jetzt + TAKT } else { n });
            }
            Err(e) => {
                eprintln!("PV: Abfrage fehlgeschlagen ({e:#})");
                next = Some(now_ts() + 60);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn realtime() -> Result<()> {
        let v: Value = serde_json::from_str(
            r#"{"success":true,"exception":"Query success!","result":{"acpower":1447.0,
            "uploadTime":"2026-11-25 13:55:52","powerdc1":443.0,"powerdc2":1095.0,"yieldtoday":9.6}}"#,
        )?;
        let (up, ac, dc1, dc2, ertrag) = parse_realtime(&v)?;
        assert_eq!(up % 86_400, 13 * 3600 + 55 * 60 + 52);
        assert_eq!((ac, dc1, dc2, ertrag), (1447, 443, 1095, 9600));
        let err: Value = serde_json::from_str(r#"{"success":false,"exception":"falsch"}"#)?;
        assert!(parse_realtime(&err).is_err());
        Ok(())
    }
}
