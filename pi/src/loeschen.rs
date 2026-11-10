//! `amis-loeschen JJJJ-MM-TT [--ja]`: loescht alle Messwerte VOR dem Tag und
//! zeigt danach den freien Speicher. Heute und gestern werden nie geloescht.
//! Ohne Datum: zeigt nur Datenbestand und Speicherstand.

use std::{
    io::{BufRead, IsTerminal, Write},
    time::Duration,
};

use anyhow::Result;
use chrono::{Days, NaiveDate};
use rusqlite::Connection;

use crate::db;

fn print_storage(path: &str) -> Result<()> {
    let s = db::system_status(path)?;
    let h = db::human;
    println!("SD-Karte frei:  {} von {}", h(s.sd_frei), h(s.sd_gesamt));
    println!("RAM frei:       {} von {}", h(s.ram_frei), h(s.ram_gesamt));
    Ok(())
}

fn min_max(con: &Connection) -> Result<Option<(i64, i64)>> {
    let r: (Option<i64>, Option<i64>) =
        con.query_row("SELECT min(ts), max(ts) FROM messwerte", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?;
    Ok(r.0.zip(r.1))
}

/// Rueckgabe: Exit-Code (0 = ok, 1 = abgelehnt, 2 = Fehler in der Eingabe)
pub fn run(datum: Option<&str>, ja: bool) -> Result<i32> {
    let path = db::db_path();
    let con = db::connect(&path, Duration::from_secs(30))?;
    let range = min_max(&con)?;

    let Some(datum) = datum else {
        if let Some((lo, hi)) = range {
            println!(
                "Daten vorhanden: {} bis {}",
                db::ts_text(lo),
                db::ts_text(hi)
            );
        }
        println!(
            "Datenbank:      {}",
            db::human(db::system_status(&path)?.datenbank)
        );
        print_storage(&path)?;
        return Ok(0);
    };

    let Ok(cutoff) = datum.parse::<NaiveDate>() else {
        println!("Ungueltiges Datum: {datum} (Beispiel: 2026-01-01)");
        return Ok(2);
    };
    let limit = db::first_protected_day(range.map(|(_, hi)| hi));
    if cutoff > limit {
        println!(
            "Abgebrochen: Heute und gestern werden nie geloescht. Spaetestes erlaubtes Datum: {limit}"
        );
        return Ok(2);
    }

    let end = db::day_start(cutoff);
    let (n, lo): (i64, Option<i64>) = con.query_row(
        "SELECT count(*), min(ts) FROM messwerte WHERE ts < ?",
        [end],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let Some(lo) = lo.filter(|_| n > 0) else {
        println!("Keine Daten vor {cutoff} vorhanden - nichts zu loeschen.");
        print_storage(&path)?;
        return Ok(0);
    };
    let first = db::day_of(lo);
    let days = (cutoff - first).num_days();
    println!(
        "Zu loeschen: alle Werte vor {cutoff} ({first} bis {}, {days} Tage, {} Zeilen)",
        cutoff - Days::new(1),
        db::thousands(n)
    );
    if !ja {
        if !std::io::stdin().is_terminal() {
            println!("Zum Bestaetigen mit 'ssh -t ...' aufrufen oder --ja anhaengen.");
            return Ok(2);
        }
        print!("Wirklich loeschen? (ja/nein) ");
        std::io::stdout().flush()?;
        let mut answer = String::new();
        std::io::stdin().lock().read_line(&mut answer)?;
        if answer.trim().to_lowercase() != "ja" {
            println!("Nichts geloescht.");
            return Ok(1);
        }
    }

    let before = db::system_status(&path)?.datenbank;
    db::delete_range(&con, lo, end)?;
    drop(con);

    let after = db::system_status(&path)?.datenbank;
    println!("Geloescht: {days} Tage ({} Zeilen)", db::thousands(n));
    println!(
        "Datenbank:      {} -> {}",
        db::human(before),
        db::human(after)
    );
    print_storage(&path)?;
    Ok(0)
}
