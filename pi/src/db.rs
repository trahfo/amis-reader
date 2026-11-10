//! Gemeinsame Datenbank-Funktionen fuer Logger, API und Loeschbefehl.
//!
//! Zeitbasis: Der AMIS-Reader liefert in "time" die Ortszeit des Zaehlers als
//! Sekunden seit 1970 (so als waere es UTC). Ein Kalendertag beginnt daher um
//! 00:00 "UTC" dieser Zahl - genau wie im bisherigen Ruby-Code.

use std::{path::Path, time::Duration};

use anyhow::{Context, Result};
use chrono::{DateTime, NaiveDate};
use rusqlite::{Connection, params_from_iter};
use serde_json::Value;

/// JSON-Schluessel des AMIS-Readers -> Spalte in der Datenbank.
pub const FIELDS: [(&str, &str); 9] = [
    ("1.8.0", "bezug_wh"),       // Zaehlerstand Bezug (Wh)
    ("2.8.0", "speisung_wh"),    // Zaehlerstand Einspeisung (Wh)
    ("3.8.1", "blind_bezug"),    // Blindenergie Bezug (varh)
    ("4.8.1", "blind_speisung"), // Blindenergie Einspeisung (varh)
    ("1.7.0", "p_bezug_w"),      // Momentanleistung Bezug (W)
    ("2.7.0", "p_speisung_w"),   // Momentanleistung Einspeisung (W)
    ("3.7.0", "q_bezug"),        // Blindleistung Bezug (var)
    ("4.7.0", "q_speisung"),     // Blindleistung Einspeisung (var)
    ("saldo", "saldo_w"),        // Saldo (W)
];

/// Eine Zeile: Zeitstempel und die neun Werte aus `FIELDS`.
pub type Row = [Option<i64>; 10];

pub fn columns() -> String {
    std::iter::once("ts")
        .chain(FIELDS.iter().map(|(_, c)| *c))
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn db_path() -> String {
    std::env::var("AMIS_DB").unwrap_or_else(|_| "/home/pi/amis/amis.db".into())
}

/// Oeffnet (und legt bei Bedarf an) die Datenbank.
pub fn connect(path: &str, busy: Duration) -> Result<Connection> {
    let new = !Path::new(path).exists();
    if new && let Some(dir) = Path::new(path).parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("Ordner {dir:?} anlegen"))?;
    }
    let con = Connection::open(path).with_context(|| format!("Datenbank {path} oeffnen"))?;
    con.busy_timeout(busy)?;
    if new {
        // muss vor dem ersten CREATE TABLE stehen; erlaubt spaeteres
        // Freigeben von Platz ohne Kopie der ganzen Datenbank
        con.execute_batch("PRAGMA auto_vacuum=INCREMENTAL;")?;
    }
    con.query_row("PRAGMA journal_mode=WAL", [], |_| Ok(()))?;
    let cols: Vec<String> = FIELDS.iter().map(|(_, c)| format!("{c} INTEGER")).collect();
    con.execute_batch(&format!(
        "PRAGMA synchronous=NORMAL;
         CREATE TABLE IF NOT EXISTS messwerte (ts INTEGER PRIMARY KEY, {});",
        cols.join(", ")
    ))?;
    Ok(con)
}

/// AMIS-JSON -> Zeile, oder None wenn kein Zeitstempel drin ist.
pub fn row_from_json(data: &Value) -> Option<Row> {
    let mut row: Row = [None; 10];
    row[0] = Some(data.get("time")?.as_i64()?);
    for (i, (key, _)) in FIELDS.iter().enumerate() {
        row[i + 1] = data.get(*key).and_then(Value::as_i64);
    }
    Some(row)
}

pub fn insert_rows(con: &mut Connection, rows: &[Row]) -> Result<()> {
    let tx = con.transaction()?;
    {
        let sql = format!(
            "INSERT OR IGNORE INTO messwerte ({}) VALUES ({})",
            columns(),
            ["?"; 10].join(", ")
        );
        let mut st = tx.prepare_cached(&sql)?;
        for r in rows {
            st.execute(params_from_iter(r.iter()))?;
        }
    }
    tx.commit()?;
    Ok(())
}

/// Loescht alle Werte mit `start <= ts < end` tageweise (kurze Sperren, der
/// Logger schreibt dazwischen weiter) und gibt den Platz an das Dateisystem
/// zurueck. Rueckgabe: Anzahl geloeschter Zeilen.
pub fn delete_range(con: &Connection, start: i64, end: i64) -> Result<usize> {
    let mut n = 0;
    let mut from = start;
    while from < end {
        let stop = (from + 86_400).min(end);
        n += con.execute(
            "DELETE FROM messwerte WHERE ts >= ? AND ts < ?",
            [from, stop],
        )?;
        // gibt freie Seiten schrittweise zurueck: bis zum Ende durchlaufen
        let mut st = con.prepare("PRAGMA incremental_vacuum")?;
        let mut rows = st.query([])?;
        while rows.next()?.is_some() {}
        from = stop;
    }
    let auto_vacuum: i64 = con.query_row("PRAGMA auto_vacuum", [], |r| r.get(0))?;
    if auto_vacuum != 2 {
        con.execute_batch("VACUUM;")?;
    }
    con.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
    Ok(n)
}

/// Neuester Tag, der nie geloescht werden darf (heute und gestern).
pub fn first_protected_day(newest_ts: Option<i64>) -> NaiveDate {
    let today = chrono::Local::now().date_naive();
    let newest = newest_ts.map_or(today, |hi| day_of(hi).min(today));
    newest - chrono::Days::new(1)
}

pub fn day_start(day: NaiveDate) -> i64 {
    day.and_hms_opt(0, 0, 0)
        .unwrap_or_default()
        .and_utc()
        .timestamp()
}

pub fn day_of(ts: i64) -> NaiveDate {
    DateTime::from_timestamp(ts, 0)
        .map(|d| d.date_naive())
        .unwrap_or_default()
}

pub fn ts_text(ts: i64) -> String {
    DateTime::from_timestamp(ts, 0)
        .map(|d| d.format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_default()
}

pub fn time_text(ts: i64) -> String {
    DateTime::from_timestamp(ts, 0)
        .map(|d| d.format("%H:%M:%S").to_string())
        .unwrap_or_default()
}

pub struct SystemStatus {
    pub ram_frei: u64,
    pub ram_gesamt: u64,
    pub sd_frei: u64,
    pub sd_gesamt: u64,
    pub datenbank: u64,
}

/// Freier RAM, freier Platz auf der SD-Karte, Groesse der Datenbank.
// statvfs-Felder sind auf dem 32-bit-Pi u32, auf dem PC u64
#[allow(clippy::useless_conversion)]
pub fn system_status(path: &str) -> Result<SystemStatus> {
    let meminfo = std::fs::read_to_string("/proc/meminfo")?;
    let mem = |key: &str| -> u64 {
        meminfo
            .lines()
            .find_map(|l| l.strip_prefix(key)?.strip_prefix(':'))
            .and_then(|v| v.split_whitespace().next()?.parse::<u64>().ok())
            .map_or(0, |kb| kb * 1024)
    };
    let dir = Path::new(path)
        .parent()
        .filter(|p| !p.as_os_str().is_empty());
    let st = nix::sys::statvfs::statvfs(dir.unwrap_or(Path::new(".")))?;
    let frag = u64::try_from(st.fragment_size()).unwrap_or(0);
    let datenbank = [path.to_string(), format!("{path}-wal")]
        .iter()
        .filter_map(|p| std::fs::metadata(p).ok())
        .map(|m| m.len())
        .sum();
    Ok(SystemStatus {
        ram_frei: mem("MemAvailable"),
        ram_gesamt: mem("MemTotal"),
        sd_frei: u64::try_from(st.blocks_available()).unwrap_or(0) * frag,
        sd_gesamt: u64::try_from(st.blocks()).unwrap_or(0) * frag,
        datenbank,
    })
}

/// Lesbare Groesse mit deutschem Komma, z. B. "1,4 GB".
pub fn human(n: u64) -> String {
    if n < 1024 {
        return format!("{n} B");
    }
    #[allow(clippy::cast_precision_loss)]
    let mut v = n as f64 / 1024.0;
    for unit in ["KB", "MB", "GB"] {
        if v < 1024.0 {
            return format!("{v:.1} {unit}").replace('.', ",");
        }
        v /= 1024.0;
    }
    format!("{v:.1} TB").replace('.', ",")
}

/// Ganzzahl mit Tausenderpunkten, z. B. "172.780".
pub fn thousands(n: i64) -> String {
    let s = n.unsigned_abs().to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push('.');
        }
        out.push(c);
    }
    if n < 0 { format!("-{out}") } else { out }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        assert_eq!(human(512), "512 B");
        assert_eq!(human(15_327_232), "14,6 MB");
        assert_eq!(thousands(172_780), "172.780");
        assert_eq!(thousands(5), "5");
        let d = NaiveDate::from_ymd_opt(2026, 11, 9).unwrap_or_default();
        assert_eq!(day_of(day_start(d) + 86_399), d);
        assert_eq!(time_text(day_start(d) + 3661), "01:01:01");
    }

    #[test]
    fn json_row() {
        let v: Value = serde_json::from_str(
            r#"{"time":1794230372,"1.8.0":66697496,"2.8.0":40048086,"3.8.1":6728699,
                "4.8.1":21826385,"1.7.0":844,"2.7.0":0,"3.7.0":45,"4.7.0":250,
                "1.128.0":0,"saldo":844}"#,
        )
        .unwrap_or_default();
        let r = row_from_json(&v);
        assert_eq!(r.map(|r| r[0]), Some(Some(1_794_230_372)));
        assert_eq!(r.map(|r| r[9]), Some(Some(844)));
        assert!(row_from_json(&Value::Null).is_none());
    }
}
