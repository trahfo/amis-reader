//! HTTP-API (nur lesend) fuer das Heimnetz.
//!
//!   /api/tage                 Liste der Tage mit Anzahl Sekunden und Luecken
//!   /api/tag/JJJJ-MM-TT.csv   Tagesdatei im bisherigen Format (Zeit;Bezug;...)
//!   /api/tag/JJJJ-MM-TT.json  dieselben Daten als JSON
//!   /api/aktuell              letzter Messwert
//!   /api/status               freier RAM, freier Platz SD-Karte, Datenbankgroesse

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
use chrono::NaiveDate;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};

use crate::db;

struct AppState {
    path: String,
    con: Mutex<Connection>,
    /// Zusammenfassungen abgeschlossener Tage (aendern sich nicht mehr)
    cache: Mutex<HashMap<NaiveDate, Value>>,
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
    prev_ts
        .filter(|p| ts - p > GAP_MARK)
        .map(|_| format!("{};;;;;;;
", db::time_text(ts - 1)))
}

/// Format wie die bisherigen Dateien in C:\so\strom (Werte in kWh / kW).
fn day_csv(con: &Connection, day: NaiveDate) -> Result<String> {
    let rows = day_rows(con, day)?;
    let a = db::day_start(day);
    // letzter Zaehlerstand des Vortags = Basis fuer Tagesbezug/Tagesspeisung
    let prev: Option<(Option<i64>, Option<i64>)> = con
        .query_row(
            "SELECT bezug_wh, speisung_wh FROM messwerte WHERE ts < ? AND ts >= ? ORDER BY ts DESC LIMIT 1",
            [a, a - 3600],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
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

async fn index(State(s): State<Shared>) -> Response {
    blocking(s, |s| {
        let hi = min_max(&lock(&s.con))?.map(|(_, hi)| db::day_of(hi).to_string());
        let heute = hi.unwrap_or_else(|| chrono::Local::now().date_naive().to_string());
        let html = format!(
            "<!doctype html><meta charset=\"utf-8\"><title>AMIS-Daten</title>\
             <h1>AMIS-Daten auf dem Pi</h1><ul>\
             <li><a href=\"/api/tage\">/api/tage</a> - alle Tage mit Anzahl Sekunden und L&uuml;cken</li>\
             <li>/api/tag/JJJJ-MM-TT.csv - Tagesdatei (z. B. <a href=\"/api/tag/{heute}.csv\">heute</a>)</li>\
             <li>/api/tag/JJJJ-MM-TT.json - Tageswerte als JSON</li>\
             <li><a href=\"/api/aktuell\">/api/aktuell</a> - letzter Messwert</li>\
             <li><a href=\"/api/status\">/api/status</a> - freier Speicher</li></ul>"
        );
        Ok(([(header::CONTENT_TYPE, "text/html; charset=utf-8")], html).into_response())
    })
    .await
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
    });
    let app = Router::new()
        .route("/", get(index))
        .route("/api/tage", get(tage))
        .route("/api/aktuell", get(aktuell))
        .route("/api/status", get(status_h))
        .route("/api/tag/{file}", get(tag))
        .fallback(not_found)
        .with_state(state);
    let port: u16 = std::env::var("API_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(8001);
    let listener = tokio::net::TcpListener::bind(("0.0.0.0", port)).await?;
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
    fn gap_marker() {
        let t = 8 * 3600 + 20 * 60 + 39; // 08:20:39
        assert_eq!(gap_line(None, t), None);
        assert_eq!(gap_line(Some(t - 30), t), None);
        assert_eq!(
            gap_line(Some(t - 985), t).as_deref(),
            Some("08:20:38;;;;;;;
")
        );
    }
}
