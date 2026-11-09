"""Gemeinsame Datenbank-Funktionen fuer Logger, API und Loeschbefehl.

Zeitbasis: Der AMIS-Reader liefert in "time" die Ortszeit des Zaehlers als
Sekunden seit 1970 (so als waere es UTC). Ein Kalendertag beginnt daher bei
calendar.timegm(datum) - genau wie im bisherigen Ruby-Code (Time.at(t).utc).
"""
import calendar
import datetime as dt
import os
import sqlite3

DB_PATH = os.environ.get("AMIS_DB", "/home/pi/amis/amis.db")

# JSON-Schluessel des AMIS-Readers -> Spalte in der Datenbank
FIELDS = [
    ("1.8.0", "bezug_wh"),        # Zaehlerstand Bezug (Wh)
    ("2.8.0", "speisung_wh"),     # Zaehlerstand Einspeisung (Wh)
    ("3.8.1", "blind_bezug"),     # Blindenergie Bezug (varh)
    ("4.8.1", "blind_speisung"),  # Blindenergie Einspeisung (varh)
    ("1.7.0", "p_bezug_w"),       # Momentanleistung Bezug (W)
    ("2.7.0", "p_speisung_w"),    # Momentanleistung Einspeisung (W)
    ("3.7.0", "q_bezug"),         # Blindleistung Bezug (var)
    ("4.7.0", "q_speisung"),      # Blindleistung Einspeisung (var)
    ("saldo", "saldo_w"),         # Saldo (W)
]
COLUMNS = ["ts"] + [c for _, c in FIELDS]

SCHEMA = (
    "CREATE TABLE IF NOT EXISTS messwerte (ts INTEGER PRIMARY KEY, "
    + ", ".join(f"{c} INTEGER" for _, c in FIELDS)
    + ")"
)


def connect(path=DB_PATH, readonly=False):
    new = not os.path.exists(path)
    if new:
        os.makedirs(os.path.dirname(path) or ".", exist_ok=True)
    con = sqlite3.connect(path, timeout=30)
    con.execute("PRAGMA busy_timeout=30000")
    if new:
        # muss vor dem ersten CREATE TABLE stehen; erlaubt spaeteres
        # Freigeben von Platz ohne Kopie der ganzen Datenbank
        con.execute("PRAGMA auto_vacuum=INCREMENTAL")
    con.execute("PRAGMA journal_mode=WAL")
    con.execute("PRAGMA synchronous=NORMAL")
    con.execute(SCHEMA)
    con.commit()
    if readonly:
        con.execute("PRAGMA query_only=ON")
    return con


def row_from_json(data):
    """AMIS-JSON -> Tupel fuer INSERT, oder None wenn unbrauchbar."""
    try:
        ts = int(data["time"])
        return (ts,) + tuple(
            int(data[k]) if data.get(k) is not None else None for k, _ in FIELDS
        )
    except (KeyError, TypeError, ValueError):
        return None


def insert_rows(con, rows):
    con.executemany(
        f"INSERT OR IGNORE INTO messwerte ({', '.join(COLUMNS)}) "
        f"VALUES ({', '.join('?' * len(COLUMNS))})",
        rows,
    )
    con.commit()


def day_start(day):
    return calendar.timegm(day.timetuple())


def day_of(ts):
    return dt.datetime.fromtimestamp(ts, dt.timezone.utc).date()


def ts_text(ts):
    return dt.datetime.fromtimestamp(ts, dt.timezone.utc).strftime("%Y-%m-%d %H:%M:%S")


def system_status(path=DB_PATH):
    """Freier RAM, freier Platz auf der SD-Karte, Groesse der Datenbank."""
    mem = {}
    with open("/proc/meminfo") as f:
        for line in f:
            k, v = line.split(":", 1)
            mem[k] = int(v.split()[0]) * 1024
    st = os.statvfs(os.path.dirname(path) or ".")
    db_size = sum(
        os.path.getsize(p) for p in (path, path + "-wal") if os.path.exists(p)
    )
    return {
        "ram_frei_bytes": mem.get("MemAvailable", mem.get("MemFree", 0)),
        "ram_gesamt_bytes": mem.get("MemTotal", 0),
        "sd_frei_bytes": st.f_bavail * st.f_frsize,
        "sd_gesamt_bytes": st.f_blocks * st.f_frsize,
        "datenbank_bytes": db_size,
    }


def human(n):
    for unit in ("B", "KB", "MB", "GB", "TB"):
        if n < 1024 or unit == "TB":
            return f"{n:.1f} {unit}".replace(".", ",") if unit != "B" else f"{n} B"
        n /= 1024
