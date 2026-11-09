#!/usr/bin/env python3
"""amis-loeschen JJJJ-MM-TT [--ja]

Loescht alle Messwerte VOR dem angegebenen Tag und zeigt danach den freien
Speicher (RAM, SD-Karte) an. Heute und gestern werden nie geloescht.
Ohne Datum: zeigt nur den Speicherstand an.
"""
import datetime as dt
import sys

import amis_db


def print_status():
    s = amis_db.system_status()
    h = amis_db.human
    print(f"Datenbank:      {h(s['datenbank_bytes'])}")
    print(f"SD-Karte frei:  {h(s['sd_frei_bytes'])} von {h(s['sd_gesamt_bytes'])}")
    print(f"RAM frei:       {h(s['ram_frei_bytes'])} von {h(s['ram_gesamt_bytes'])}")


def main(argv):
    args = [a for a in argv if not a.startswith("-")]
    yes = "--ja" in argv
    if "-h" in argv or "--help" in argv or len(args) > 1:
        print(__doc__.strip())
        return 0
    con = amis_db.connect()
    if not args:
        lo, hi = con.execute("SELECT min(ts), max(ts) FROM messwerte").fetchone()
        if lo:
            print(f"Daten vorhanden: {amis_db.ts_text(lo)} bis {amis_db.ts_text(hi)}")
        print_status()
        return 0

    try:
        cutoff = dt.date.fromisoformat(args[0])
    except ValueError:
        print(f"Ungueltiges Datum: {args[0]} (Beispiel: 2026-01-01)")
        return 2
    hi = con.execute("SELECT max(ts) FROM messwerte").fetchone()[0]
    newest = amis_db.day_of(hi) if hi else dt.date.today()
    limit = min(newest, dt.date.today()) - dt.timedelta(days=1)
    if cutoff > limit:
        print(f"Abgebrochen: Heute und gestern werden nie geloescht. "
              f"Spaetestes erlaubtes Datum: {limit}")
        return 2

    end = amis_db.day_start(cutoff)
    n, lo = con.execute(
        "SELECT count(*), min(ts) FROM messwerte WHERE ts < ?", (end,)).fetchone()
    if not n:
        print(f"Keine Daten vor {cutoff} vorhanden - nichts zu loeschen.")
        print_status()
        return 0
    days = (cutoff - amis_db.day_of(lo)).days
    print(f"Zu loeschen: alle Werte vor {cutoff} "
          f"({amis_db.ts_text(lo)[:10]} bis {cutoff - dt.timedelta(days=1)}, "
          f"{days} Tage, {n:_} Zeilen)".replace("_", "."))
    if not yes:
        if not sys.stdin.isatty():
            print("Zum Bestaetigen mit 'ssh -t ...' aufrufen oder --ja anhaengen.")
            return 2
        if input("Wirklich loeschen? (ja/nein) ").strip().lower() != "ja":
            print("Nichts geloescht.")
            return 1

    before = amis_db.system_status()["datenbank_bytes"]
    # tageweise loeschen: kurze Sperren, der Logger schreibt dazwischen weiter
    start = amis_db.day_start(amis_db.day_of(lo))
    while start < end:
        stop = min(start + 86400, end)
        con.execute("DELETE FROM messwerte WHERE ts < ?", (stop,))
        con.commit()
        con.execute("PRAGMA incremental_vacuum").fetchall()
        con.commit()
        start = stop
    if con.execute("PRAGMA auto_vacuum").fetchone()[0] != 2:
        print("Gebe Platz frei (VACUUM) ...")
        con.execute("VACUUM")
    con.execute("PRAGMA wal_checkpoint(TRUNCATE)").fetchall()
    con.close()
    after = amis_db.system_status()["datenbank_bytes"]
    print(f"Geloescht: {days} Tage ({n:_} Zeilen)".replace("_", "."))
    print(f"Datenbank:      {amis_db.human(before)} -> {amis_db.human(after)}")
    s = amis_db.system_status()
    h = amis_db.human
    print(f"SD-Karte frei:  {h(s['sd_frei_bytes'])} von {h(s['sd_gesamt_bytes'])}")
    print(f"RAM frei:       {h(s['ram_frei_bytes'])} von {h(s['ram_gesamt_bytes'])}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
