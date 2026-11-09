#!/usr/bin/env python3
"""AMIS-API: liest die gespeicherten Messwerte (nur lesend) und liefert sie
im Heimnetz per HTTP aus.

  /api/tage                 Liste der Tage mit Anzahl Sekunden und Luecken
  /api/tag/JJJJ-MM-TT.csv   Tagesdatei im bisherigen Format (Zeit;Bezug;...)
  /api/tag/JJJJ-MM-TT.json  dieselben Daten als JSON
  /api/aktuell              letzter Messwert
  /api/status               freier RAM, freier Platz SD-Karte, Datenbankgroesse
"""
import datetime as dt
import json
import os
import re
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import amis_db

PORT = int(os.environ.get("API_PORT", "8001"))

_local = threading.local()
_cache = {}  # Tag -> Zusammenfassung (nur fuer abgeschlossene Tage)
_cache_lock = threading.Lock()


def db():
    if not hasattr(_local, "con"):
        _local.con = amis_db.connect(readonly=True)
    return _local.con


def day_rows(day):
    a = amis_db.day_start(day)
    return db().execute(
        f"SELECT {', '.join(amis_db.COLUMNS)} FROM messwerte "
        "WHERE ts >= ? AND ts < ? ORDER BY ts",
        (a, a + 86400),
    ).fetchall()


def summary(day):
    a = amis_db.day_start(day)
    ts = [r[0] for r in db().execute(
        "SELECT ts FROM messwerte WHERE ts >= ? AND ts < ? ORDER BY ts", (a, a + 86400))]
    gaps = sum(1 for x, y in zip(ts, ts[1:]) if y - x > 1)
    return {
        "tag": day.isoformat(),
        "sekunden": len(ts),
        "luecken": gaps,
        "erster": amis_db.ts_text(ts[0])[11:] if ts else None,
        "letzter": amis_db.ts_text(ts[-1])[11:] if ts else None,
    }


def all_days():
    lo, hi = db().execute("SELECT min(ts), max(ts) FROM messwerte").fetchone()
    if lo is None:
        return []
    first, last = amis_db.day_of(lo), amis_db.day_of(hi)
    out, day = [], first
    with _cache_lock:
        for k in [k for k in _cache if k < first]:
            del _cache[k]
    while day <= last:
        s = _cache.get(day)
        if s is None:
            s = summary(day)
            if day < last:  # abgeschlossene Tage aendern sich nicht mehr
                with _cache_lock:
                    _cache[day] = s
        if s["sekunden"]:
            out.append(s)
        day += dt.timedelta(days=1)
    return out


def num(x):
    return "" if x is None else repr(round(x, 3))


def day_csv(day):
    """Format wie die bisherigen Dateien in C:\\so\\strom (Werte in kWh/kW)."""
    rows = day_rows(day)
    a = amis_db.day_start(day)
    prev = db().execute(
        "SELECT bezug_wh, speisung_wh FROM messwerte WHERE ts < ? AND ts >= ? "
        "ORDER BY ts DESC LIMIT 1", (a, a - 3600)).fetchone()
    lines = ["Zeit;Bezug;Speisung;Verbrauch;Einspeisung;Saldo;Tagesbezug;Tagesspeisung"]
    for ts, bezug, speisung, _b3, _b4, p1, p2, _q3, _q4, saldo in rows:
        tb = ts_ = None
        if prev and bezug is not None and speisung is not None:
            tb, ts_ = (bezug - prev[0]) / 1000, (speisung - prev[1]) / 1000
        lines.append(";".join([
            amis_db.ts_text(ts)[11:],
            num(bezug / 1000 if bezug is not None else None),
            num(speisung / 1000 if speisung is not None else None),
            num(p1 / 1000 if p1 is not None else None),
            num(-p2 / 1000 if p2 is not None else None),
            num(saldo / 1000 if saldo is not None else None),
            num(tb), num(ts_),
        ]))
    return "\r\n".join(lines) + "\r\n"


def row_dict(r):
    d = dict(zip(amis_db.COLUMNS, r))
    d["zeit"] = amis_db.ts_text(r[0])
    return d


def status():
    s = amis_db.system_status()
    hi = db().execute("SELECT max(ts) FROM messwerte").fetchone()[0]
    s["letzter_messwert"] = amis_db.ts_text(hi) if hi else None
    s["lesbar"] = {k: amis_db.human(v) for k, v in s.items() if k.endswith("_bytes")}
    return s


INDEX = """<!doctype html><meta charset="utf-8"><title>AMIS-Daten</title>
<h1>AMIS-Daten auf dem Pi</h1><ul>
<li><a href="/api/tage">/api/tage</a> - alle Tage mit Anzahl Sekunden und Luecken</li>
<li>/api/tag/JJJJ-MM-TT.csv - Tagesdatei (z. B. <a href="/api/tag/{heute}.csv">heute</a>)</li>
<li>/api/tag/JJJJ-MM-TT.json - Tageswerte als JSON</li>
<li><a href="/api/aktuell">/api/aktuell</a> - letzter Messwert</li>
<li><a href="/api/status">/api/status</a> - freier Speicher</li></ul>"""


class Handler(BaseHTTPRequestHandler):
    def send(self, code, body, ctype="application/json; charset=utf-8", extra=None):
        data = body.encode("utf-8")
        self.send_response(code)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(data)))
        for k, v in (extra or {}).items():
            self.send_header(k, v)
        self.end_headers()
        try:
            self.wfile.write(data)
        except (BrokenPipeError, ConnectionResetError):
            pass  # Abrufer hat vorzeitig beendet

    def js(self, obj, code=200):
        self.send(code, json.dumps(obj, ensure_ascii=False, indent=1))

    def do_GET(self):
        path = self.path.split("?", 1)[0].rstrip("/") or "/"
        try:
            if path == "/":
                hi = db().execute("SELECT max(ts) FROM messwerte").fetchone()[0]
                heute = amis_db.day_of(hi).isoformat() if hi else dt.date.today().isoformat()
                return self.send(200, INDEX.format(heute=heute), "text/html; charset=utf-8")
            if path == "/api/tage":
                return self.js(all_days())
            if path == "/api/aktuell":
                r = db().execute(
                    f"SELECT {', '.join(amis_db.COLUMNS)} FROM messwerte "
                    "ORDER BY ts DESC LIMIT 1").fetchone()
                return self.js(row_dict(r) if r else None)
            if path == "/api/status":
                return self.js(status())
            m = re.fullmatch(r"/api/tag/(\d{4}-\d{2}-\d{2})\.(csv|json)", path)
            if m:
                day = dt.date.fromisoformat(m.group(1))
                if m.group(2) == "csv":
                    return self.send(200, day_csv(day), "text/csv; charset=utf-8", {
                        "Content-Disposition": f'attachment; filename="{day}.csv"'})
                return self.js([row_dict(r) for r in day_rows(day)])
            return self.js({"fehler": "unbekannte Adresse", "hilfe": "/"}, 404)
        except ValueError as e:
            return self.js({"fehler": str(e)}, 400)

    def log_message(self, fmt, *args):
        pass  # keine Zugriffsprotokolle ins Journal (schont die SD-Karte)


def main():
    amis_db.connect().close()  # legt die Datenbank an, falls noch nicht da
    srv = ThreadingHTTPServer(("0.0.0.0", PORT), Handler)
    print(f"AMIS-API laeuft auf Port {PORT}", flush=True)
    srv.serve_forever()


if __name__ == "__main__":
    main()
