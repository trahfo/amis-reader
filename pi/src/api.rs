//! HTTP-API und Webseite fuer das Heimnetz.
//!
//!   /                         Webseite: Diagramme, Tage, Befehle
//!   /api/tage                 Liste der Tage mit Anzahl Sekunden und Luecken
//!   /api/tag/JJJJ-MM-TT.csv   Tagesdatei im bisherigen Format (Zeit;Bezug;...)
//!   /api/tag/JJJJ-MM-TT.json  dieselben Daten als JSON
//!   /api/aktuell              letzter Messwert
//!   /api/status               freier RAM, freier Platz SD-Karte, Datenbankgroesse
//!   /api/verlauf/JJJJ-MM-TT   Tagesverlauf in 30-s-Schritten (Diagramme)
//!   /api/tageszeit/JJJJ-MM-TT/hh:mm:ss  Zaehlerstaende der naechstgelegenen Sekunde
//!                             als Text "Datum;Zeit;Bezug kWh;Einspeisung kWh"
//!   DELETE /api/tag/JJJJ-MM-TT  einen Tag loeschen (nie heute oder gestern)

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Result, anyhow};
use axum::{
    Router,
    extract::{Path, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use chrono::{NaiveDate, NaiveTime};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};

use crate::{db, pv};

struct AppState {
    path: String,
    con: Mutex<Connection>,
    /// Zusammenfassungen abgeschlossener Tage (aendern sich nicht mehr)
    cache: Mutex<HashMap<NaiveDate, Value>>,
    /// PV-Werte des laufenden Tages aus der SolaX-Cloud (nur fuer die Diagramme)
    pv: pv::Shared,
}

type Shared = Arc<AppState>;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn day_rows(con: &Connection, day: NaiveDate) -> Result<Vec<db::Row>> {
    let a = db::day_start(day);
    let mut st = con.prepare_cached(&format!(
        "SELECT {} FROM messwerte WHERE ts >= ? AND ts < ? ORDER BY ts",
        db::columns()
    ))?;
    let rows = st.query_map([a, a + 86_400], |r| {
        let mut row: db::Row = [None; 10];
        for (i, v) in row.iter_mut().enumerate() {
            *v = r.get(i)?;
        }
        Ok(row)
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

fn summary(con: &Connection, day: NaiveDate) -> Result<Value> {
    let a = db::day_start(day);
    let mut st =
        con.prepare_cached("SELECT ts FROM messwerte WHERE ts >= ? AND ts < ? ORDER BY ts")?;
    let ts: Vec<i64> = st
        .query_map([a, a + 86_400], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let gaps = ts.windows(2).filter(|w| w[1] - w[0] > 1).count();
    Ok(json!({
        "tag": day.to_string(),
        "sekunden": ts.len(),
        "luecken": gaps,
        "erster": ts.first().map(|&t| db::time_text(t)),
        "letzter": ts.last().map(|&t| db::time_text(t)),
    }))
}

fn min_max(con: &Connection) -> Result<Option<(i64, i64)>> {
    let r: (Option<i64>, Option<i64>) =
        con.query_row("SELECT min(ts), max(ts) FROM messwerte", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?;
    Ok(r.0.zip(r.1))
}

fn all_days(s: &AppState) -> Result<Value> {
    let con = lock(&s.con);
    let Some((lo, hi)) = min_max(&con)? else {
        return Ok(json!([]));
    };
    let (first, last) = (db::day_of(lo), db::day_of(hi));
    let protected = db::first_protected_day(Some(hi));
    let mut cache = lock(&s.cache);
    cache.retain(|d, _| *d >= first);
    let mut out = Vec::new();
    for day in first.iter_days().take_while(|d| *d <= last) {
        let sum = match cache.get(&day) {
            Some(v) => v.clone(),
            None => {
                let v = summary(&con, day)?;
                if day < last {
                    cache.insert(day, v.clone());
                }
                v
            }
        };
        if sum["sekunden"].as_u64().unwrap_or(0) > 0 {
            let mut sum = sum;
            sum["loeschbar"] = json!(day < protected);
            out.push(sum);
        }
    }
    Ok(Value::Array(out))
}

/// Zahl wie in den bisherigen CSV-Dateien: hoechstens 3 Nachkommastellen, z. B. "66699.366", "0.0".
fn num(x: Option<f64>) -> String {
    x.map(|v| format!("{:?}", (v * 1000.0).round() / 1000.0))
        .unwrap_or_default()
}

#[allow(clippy::cast_precision_loss)]
fn kilo(x: Option<i64>) -> Option<f64> {
    x.map(|v| v as f64 / 1000.0)
}

/// Lueckenzeile: Ist seit dem letzten Wert mehr als GAP_MARK vergangen, steht
/// vor dem neuen Wert eine leere Zeile mit der Zeit 1 s davor - so sieht man
/// den Ausfall auch in Diagrammen.
const GAP_MARK: i64 = 30;

fn gap_line(prev_ts: Option<i64>, ts: i64) -> Option<String> {
    prev_ts.filter(|p| ts - p > GAP_MARK).map(|_| {
        format!(
            "{};;;;;;;
",
            db::time_text(ts - 1)
        )
    })
}

/// Letzter Zaehlerstand des Vortags (hoechstens 1 h vor Mitternacht) =
/// Basis fuer Tagesbezug/Tagesspeisung.
type Counters = (Option<i64>, Option<i64>);

fn prev_counters(con: &Connection, day_start: i64) -> Result<Option<Counters>> {
    Ok(con
        .query_row(
            "SELECT bezug_wh, speisung_wh FROM messwerte WHERE ts < ? AND ts >= ? ORDER BY ts DESC LIMIT 1",
            [day_start, day_start - 3600],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?)
}

/// Schrittweite der Diagrammdaten in Sekunden
const STEP: i64 = 30;

fn round3(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}

/// Tagesverlauf fuer die Diagramme: je 30 s ein Punkt
/// `[Sekunde des Tages, Saldo kW (Mittel), Tagesbezug kWh, Tagesspeisung kWh,
/// Saldo kW (kleinster Sekundenwert), Saldo kW (groesster Sekundenwert)]` -
/// min/max zeigen kurze Spitzen (z. B. Anlauf der Kuehltruhe), die im Mittel
/// verschwinden.
#[allow(clippy::cast_precision_loss)]
fn verlauf(con: &Connection, day: NaiveDate) -> Result<Value> {
    let a = db::day_start(day);
    let base = match prev_counters(con, a)? {
        Some(c) => c,
        // kein Wert kurz vor Mitternacht: ab dem ersten Wert des Tages zaehlen
        None => con.query_row(
            "SELECT min(bezug_wh), min(speisung_wh) FROM messwerte WHERE ts >= ? AND ts < ?",
            [a, a + 86_400],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?,
    };
    let mut st = con.prepare_cached(
        "SELECT (ts - ?1) / ?3, avg(saldo_w), max(bezug_wh), max(speisung_wh),          min(saldo_w), max(saldo_w) FROM messwerte WHERE ts >= ?1 AND ts < ?2 GROUP BY 1 ORDER BY 1",
    )?;
    let diff =
        |now: Option<i64>, b: Option<i64>| now.zip(b).map(|(n, b)| round3((n - b) as f64 / 1000.0));
    let pts = st
        .query_map([a, a + 86_400, STEP], |r| {
            let (slot, saldo, bezug, speisung): (i64, Option<f64>, Option<i64>, Option<i64>) =
                (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?);
            let (lo, hi): (Option<i64>, Option<i64>) = (r.get(4)?, r.get(5)?);
            let kw = |w: Option<i64>| w.map(|w| round3(w as f64 / 1000.0));
            Ok(json!([
                slot * STEP,
                saldo.map(|w| round3(w / 1000.0)),
                diff(bezug, base.0),
                diff(speisung, base.1),
                kw(lo),
                kw(hi),
            ]))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(json!({ "tag": day.to_string(), "schritt": STEP, "punkte": pts }))
}

/// Format wie die bisherigen Dateien in C:\so\strom (Werte in kWh / kW).
fn day_csv(con: &Connection, day: NaiveDate) -> Result<String> {
    let rows = day_rows(con, day)?;
    let prev = prev_counters(con, db::day_start(day))?;
    let mut out = String::from(
        "Zeit;Bezug;Speisung;Verbrauch;Einspeisung;Saldo;Tagesbezug;Tagesspeisung\r\n",
    );
    let mut prev_ts: Option<i64> = None;
    for r in rows {
        if let Some(t) = r[0] {
            if let Some(line) = gap_line(prev_ts, t) {
                out.push_str(&line);
            }
            prev_ts = Some(t);
        }
        let [ts, bezug, speisung, _, _, p1, p2, _, _, saldo] = r;
        let diff = |now: Option<i64>, base: Option<i64>| kilo(now.zip(base).map(|(n, b)| n - b));
        let (tb, tsp) = match prev {
            Some((b0, s0)) => (diff(bezug, b0), diff(speisung, s0)),
            None => (None, None),
        };
        let fields = [
            db::time_text(ts.unwrap_or_default()),
            num(kilo(bezug)),
            num(kilo(speisung)),
            num(kilo(p1)),
            num(kilo(p2.map(|v| -v))),
            num(kilo(saldo)),
            num(tb),
            num(tsp),
        ];
        out.push_str(&fields.join(";"));
        out.push_str("\r\n");
    }
    Ok(out)
}

/// Zaehlerstaende der Sekunde, die `ts` am naechsten liegt (bei Gleichstand die fruehere):
/// "JJJJ-MM-TT;hh:mm:ss;Bezug kWh;Einspeisung kWh"
fn nearest_line(con: &Connection, ts: i64) -> Result<Option<String>> {
    type Z = (i64, Option<i64>, Option<i64>);
    let mut best: Option<Z> = None;
    for sql in [
        "SELECT ts, bezug_wh, speisung_wh FROM messwerte WHERE ts <= ?1 ORDER BY ts DESC LIMIT 1",
        "SELECT ts, bezug_wh, speisung_wh FROM messwerte WHERE ts > ?1 ORDER BY ts LIMIT 1",
    ] {
        let c: Option<Z> = con
            .query_row(sql, [ts], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .optional()?;
        if let Some(c) = c
            && best.is_none_or(|b| (c.0 - ts).abs() < (b.0 - ts).abs())
        {
            best = Some(c);
        }
    }
    Ok(best.map(|(t, b, s)| {
        format!("{};{};{}", db::ts_text(t).replace(' ', ";"), num(kilo(b)), num(kilo(s)))
    }))
}

fn row_json(r: &db::Row) -> Value {
    let mut m = serde_json::Map::new();
    m.insert("ts".into(), json!(r[0]));
    for (i, (_, col)) in db::FIELDS.iter().enumerate() {
        m.insert((*col).into(), json!(r[i + 1]));
    }
    m.insert("zeit".into(), json!(db::ts_text(r[0].unwrap_or_default())));
    Value::Object(m)
}

fn latest(con: &Connection) -> Result<Value> {
    let r = con
        .query_row(
            &format!(
                "SELECT {} FROM messwerte ORDER BY ts DESC LIMIT 1",
                db::columns()
            ),
            [],
            |r| {
                let mut row: db::Row = [None; 10];
                for (i, v) in row.iter_mut().enumerate() {
                    *v = r.get(i)?;
                }
                Ok(row)
            },
        )
        .optional()?;
    Ok(r.as_ref().map_or(Value::Null, row_json))
}

fn status(s: &AppState) -> Result<Value> {
    let st = db::system_status(&s.path)?;
    let hi = min_max(&lock(&s.con))?.map(|(_, hi)| db::ts_text(hi));
    let h = db::human;
    Ok(json!({
        "ram_frei_bytes": st.ram_frei,
        "ram_gesamt_bytes": st.ram_gesamt,
        "sd_frei_bytes": st.sd_frei,
        "sd_gesamt_bytes": st.sd_gesamt,
        "datenbank_bytes": st.datenbank,
        "letzter_messwert": hi,
        "lesbar": {
            "ram_frei": h(st.ram_frei), "ram_gesamt": h(st.ram_gesamt),
            "sd_frei": h(st.sd_frei), "sd_gesamt": h(st.sd_gesamt),
            "datenbank": h(st.datenbank),
        },
    }))
}

fn json_resp(code: StatusCode, v: &Value) -> Response {
    let body = serde_json::to_string_pretty(v).unwrap_or_default();
    (
        code,
        [(header::CONTENT_TYPE, "application/json; charset=utf-8")],
        body,
    )
        .into_response()
}

fn error_resp(e: &anyhow::Error) -> Response {
    json_resp(
        StatusCode::INTERNAL_SERVER_ERROR,
        &json!({ "fehler": e.to_string() }),
    )
}

/// Datenbankarbeit ausserhalb des Async-Teils erledigen.
async fn blocking<F>(s: Shared, f: F) -> Response
where
    F: FnOnce(&AppState) -> Result<Response> + Send + 'static,
{
    match tokio::task::spawn_blocking(move || f(&s)).await {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => error_resp(&e),
        Err(e) => error_resp(&anyhow!(e)),
    }
}

async fn index() -> Response {
    (
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        include_str!("web/index.html"),
    )
        .into_response()
}

async fn tage(State(s): State<Shared>) -> Response {
    blocking(s, |s| Ok(json_resp(StatusCode::OK, &all_days(s)?))).await
}

async fn aktuell(State(s): State<Shared>) -> Response {
    blocking(s, |s| {
        Ok(json_resp(StatusCode::OK, &latest(&lock(&s.con))?))
    })
    .await
}

async fn status_h(State(s): State<Shared>) -> Response {
    blocking(s, |s| Ok(json_resp(StatusCode::OK, &status(s)?))).await
}

async fn tag(State(s): State<Shared>, Path(file): Path<String>) -> Response {
    let parsed = file
        .rsplit_once('.')
        .and_then(|(d, ext)| Some((d.parse::<NaiveDate>().ok()?, ext.to_string())));
    let Some((day, ext)) = parsed.filter(|(_, e)| e == "csv" || e == "json") else {
        return json_resp(
            StatusCode::BAD_REQUEST,
            &json!({ "fehler": "Adresse wie /api/tag/2026-11-09.csv oder .json" }),
        );
    };
    blocking(s, move |s| {
        let con = lock(&s.con);
        if ext == "csv" {
            let disp = format!("attachment; filename=\"{day}.csv\"");
            Ok((
                [
                    (header::CONTENT_TYPE, "text/csv; charset=utf-8".to_string()),
                    (header::CONTENT_DISPOSITION, disp),
                ],
                day_csv(&con, day)?,
            )
                .into_response())
        } else {
            let rows: Vec<Value> = day_rows(&con, day)?.iter().map(row_json).collect();
            Ok(json_resp(StatusCode::OK, &Value::Array(rows)))
        }
    })
    .await
}

async fn verlauf_h(State(s): State<Shared>, Path(day): Path<String>) -> Response {
    let Ok(day) = day.parse::<NaiveDate>() else {
        return json_resp(
            StatusCode::BAD_REQUEST,
            &json!({ "fehler": "Adresse wie /api/verlauf/2026-11-09" }),
        );
    };
    blocking(s, move |s| {
        let mut v = verlauf(&lock(&s.con), day)?;
        // PV nur fuer den laufenden Tag: [Sekunde, PV kW, PV Ost kW, PV West kW, Ertrag kWh]
        let g = lock(&s.pv);
        if g.tag == Some(day) {
            #[allow(clippy::cast_precision_loss)]
            let k = |w: i64| round3(w as f64 / 1000.0);
            v["pv"] = g.punkte.iter().map(|p| json!([p[0], k(p[1]), k(p[2]), k(p[3]), k(p[4])])).collect();
        }
        drop(g);
        Ok(json_resp(StatusCode::OK, &v))
    })
    .await
}

/// Zaehlerstaende zur naechstgelegenen Sekunde als Text, z. B.
/// GET /api/tageszeit/2026-11-27/12:30:00 -> "2026-11-27;12:30:00;66699.366;1234.5"
async fn tageszeit(State(s): State<Shared>, Path((day, time)): Path<(String, String)>) -> Response {
    let t = NaiveTime::parse_from_str(&time, "%H:%M:%S")
        .or_else(|_| NaiveTime::parse_from_str(&time, "%H:%M"))
        .ok();
    let Some(ts) = day
        .parse::<NaiveDate>()
        .ok()
        .zip(t)
        .map(|(d, t)| d.and_time(t).and_utc().timestamp())
    else {
        return json_resp(
            StatusCode::BAD_REQUEST,
            &json!({ "fehler": "Adresse wie /api/tageszeit/2026-11-27/12:30:00" }),
        );
    };
    blocking(s, move |s| match nearest_line(&lock(&s.con), ts)? {
        Some(line) => Ok(([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], line).into_response()),
        None => Ok(json_resp(StatusCode::NOT_FOUND, &json!({ "fehler": "keine Messwerte" }))),
    })
    .await
}

/// Einen ganzen Tag loeschen; heute und gestern nie.
async fn tag_loeschen(State(s): State<Shared>, Path(day): Path<String>) -> Response {
    let Ok(day) = day.parse::<NaiveDate>() else {
        return json_resp(
            StatusCode::BAD_REQUEST,
            &json!({ "fehler": "Adresse wie DELETE /api/tag/2026-11-09" }),
        );
    };
    blocking(s, move |s| {
        let hi = min_max(&lock(&s.con))?.map(|(_, hi)| hi);
        let protected = db::first_protected_day(hi);
        if day >= protected {
            return Ok(json_resp(
                StatusCode::CONFLICT,
                &json!({ "fehler": format!("Heute und gestern werden nie geloescht (erst ab {protected} gesperrt)") }),
            ));
        }
        let con = db::connect(&s.path, Duration::from_secs(30))?;
        let a = db::day_start(day);
        let n = db::delete_range(&con, a, a + 86_400)?;
        drop(con);
        lock(&s.cache).remove(&day);
        println!("Tag {day} geloescht ({n} Zeilen)");
        let mut st = status(s)?;
        st["geloescht"] = json!(day.to_string());
        st["zeilen"] = json!(n);
        Ok(json_resp(StatusCode::OK, &st))
    })
    .await
}

async fn not_found() -> Response {
    json_resp(
        StatusCode::NOT_FOUND,
        &json!({ "fehler": "unbekannte Adresse", "hilfe": "/" }),
    )
}

pub async fn run() -> Result<()> {
    let path = db::db_path();
    let con = db::connect(&path, Duration::from_secs(30))?;
    con.execute_batch("PRAGMA query_only=ON;")?;
    let state = Arc::new(AppState {
        path,
        con: Mutex::new(con),
        cache: Mutex::new(HashMap::new()),
        pv: pv::Shared::default(),
    });
    match pv::Settings::from_env() {
        Some(cfg) => {
            tokio::spawn(pv::run(cfg, state.pv.clone()));
        }
        None => println!("PV: SOLAX_TOKEN/SOLAX_SN nicht gesetzt - keine PV-Werte"),
    }
    let app = Router::new()
        .route("/", get(index))
        .route("/api/tage", get(tage))
        .route("/api/aktuell", get(aktuell))
        .route("/api/status", get(status_h))
        .route("/api/tag/{file}", get(tag).delete(tag_loeschen))
        .route("/api/verlauf/{day}", get(verlauf_h))
        .route("/api/tageszeit/{day}/{time}", get(tageszeit))
        .fallback(not_found)
        .with_state(state);
    let port: u16 = std::env::var("API_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(8001);
    let listener = tokio::net::TcpListener::bind(("::", port)).await?;
    println!("AMIS-API laeuft auf Port {port}");
    axum::serve(listener, app).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn number_format() {
        assert_eq!(num(Some(66_699.366)), "66699.366");
        assert_eq!(num(Some(0.0)), "0.0");
        assert_eq!(num(Some(3.0)), "3.0");
        assert_eq!(num(Some(-0.006)), "-0.006");
        assert_eq!(num(None), "");
    }

    #[test]
    fn verlauf_und_loeschen() -> Result<()> {
        let path = std::env::temp_dir().join(format!("amis-test-{}.db", std::process::id()));
        let path = path.to_string_lossy().into_owned();
        let mut con = db::connect(&path, Duration::from_secs(1))?;
        let day: NaiveDate = "2026-11-08".parse()?;
        let a = db::day_start(day);
        // Vortag 23:59:59, dann 00:00:00..00:00:59 und nach einer Luecke 01:00:00
        let row = |ts: i64, bezug: i64, saldo: i64| {
            let mut r: db::Row = [None; 10];
            r[0] = Some(ts);
            r[1] = Some(bezug);
            r[2] = Some(500);
            r[9] = Some(saldo);
            r
        };
        let mut rows = vec![row(a - 1, 10_000, 0)];
        rows.extend((0..60).map(|i| row(a + i, 10_000 + i, 1000 + i)));
        rows.push(row(a + 3600, 12_000, -400));
        db::insert_rows(&mut con, &rows)?;

        let v = verlauf(&con, day)?;
        let p = v["punkte"].as_array().cloned().unwrap_or_default();
        assert_eq!(p.len(), 3);
        // 00:00:00-00:00:29: Saldo im Mittel 1014.5 W, Tagesbezug 29 Wh
        // dazu kleinster und groesster Sekundenwert des Saldos (Spitzen)
        assert_eq!(p[0], json!([0, 1.015, 0.029, 0.0, 1.0, 1.029]));
        assert_eq!(p[1], json!([30, 1.045, 0.059, 0.0, 1.03, 1.059]));
        assert_eq!(p[2], json!([3600, -0.4, 2.0, 0.0, -0.4, -0.4]));

        // naechstgelegene Sekunde: exakt, davor, Gleichstand -> frueher, in der Luecke
        assert_eq!(nearest_line(&con, a + 5)?.as_deref(), Some("2026-11-08;00:00:05;10.005;0.5"));
        assert_eq!(nearest_line(&con, a - 100)?.as_deref(), Some("2026-11-07;23:59:59;10.0;0.5"));
        assert_eq!(nearest_line(&con, a + 1829)?.as_deref(), Some("2026-11-08;00:00:59;10.059;0.5"));
        assert_eq!(nearest_line(&con, a + 1830)?.as_deref(), Some("2026-11-08;01:00:00;12.0;0.5"));
        assert_eq!(nearest_line(&con, a + 99_999)?.as_deref(), Some("2026-11-08;01:00:00;12.0;0.5"));

        // nur der Tag selbst wird geloescht, nicht der Vortag
        assert_eq!(db::delete_range(&con, a, a + 86_400)?, 61);
        let left: i64 = con.query_row("SELECT count(*) FROM messwerte", [], |r| r.get(0))?;
        assert_eq!(left, 1);
        drop(con);
        for ext in ["", "-wal", "-shm"] {
            std::fs::remove_file(format!("{path}{ext}")).ok();
        }
        Ok(())
    }

    #[test]
    fn gap_marker() {
        let t = 8 * 3600 + 20 * 60 + 39; // 08:20:39
        assert_eq!(gap_line(None, t), None);
        assert_eq!(gap_line(Some(t - 30), t), None);
        assert_eq!(
            gap_line(Some(t - 985), t).as_deref(),
            Some(
                "08:20:38;;;;;;;
"
            )
        );
    }
}
