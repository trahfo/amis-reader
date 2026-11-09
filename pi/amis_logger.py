#!/usr/bin/env python3
"""AMIS-Logger: empfaengt die Messwerte des AMIS-Readers per MQTT und
speichert sie in SQLite (eine Zeile pro Sekunde).

Schreibt gesammelt alle FLUSH_SECONDS Sekunden (schont die SD-Karte).
Ist die Datenbank gerade gesperrt (z. B. waehrend amis-loeschen), bleiben
die Werte im Speicher und werden beim naechsten Mal geschrieben.
"""
import json
import logging
import os
import signal
import threading
import time

import paho.mqtt.client as mqtt

import amis_db

MQTT_HOST = os.environ.get("MQTT_HOST", "127.0.0.1")
MQTT_PORT = int(os.environ.get("MQTT_PORT", "1883"))
MQTT_USER = os.environ.get("MQTT_USER")
MQTT_PASSWORD = os.environ.get("MQTT_PASSWORD")
MQTT_TOPIC = os.environ.get("MQTT_TOPIC", "amis/zaehler")
MQTT_STATUS_TOPIC = os.environ.get("MQTT_STATUS_TOPIC", "amis/status")
FLUSH_SECONDS = float(os.environ.get("FLUSH_SECONDS", "10"))
WARN_AFTER = float(os.environ.get("WARN_AFTER", "60"))

logging.basicConfig(level=logging.INFO, format="%(levelname)s %(message)s")
log = logging.getLogger("amis-logger")

buffer = []
lock = threading.Lock()
stop = threading.Event()
last_msg = time.monotonic()


def on_connect(client, userdata, flags, *rest):
    rc = rest[0] if rest else 0
    log.info("Mit Broker %s:%s verbunden (%s)", MQTT_HOST, MQTT_PORT, rc)
    client.subscribe([(MQTT_TOPIC, 1), (MQTT_STATUS_TOPIC, 1)])


def on_disconnect(client, userdata, *rest):
    log.warning("Verbindung zum Broker getrennt %s - verbinde neu", rest)


def on_message(client, userdata, msg):
    global last_msg
    payload = msg.payload.decode("utf-8", "replace")
    if msg.topic == MQTT_STATUS_TOPIC:
        log.info("AMIS-Status: %s", payload)
        return
    try:
        row = amis_db.row_from_json(json.loads(payload))
    except ValueError:
        row = None
    if row is None:
        log.warning("Unbrauchbare Nachricht: %.200s", payload)
        return
    last_msg = time.monotonic()
    with lock:
        buffer.append(row)


def flush(con):
    global buffer
    with lock:
        rows, buffer = buffer, []
    if not rows:
        return
    try:
        amis_db.insert_rows(con, rows)
    except Exception as e:  # z. B. "database is locked"
        log.warning("Schreiben fehlgeschlagen (%s) - neuer Versuch spaeter", e)
        try:
            con.rollback()
        except Exception:
            pass
        with lock:
            buffer = rows + buffer


def make_client():
    cid = f"amis-logger-{os.uname().nodename}"
    try:
        c = mqtt.Client(mqtt.CallbackAPIVersion.VERSION2, client_id=cid, clean_session=False)
    except AttributeError:  # paho-mqtt < 2.0
        c = mqtt.Client(client_id=cid, clean_session=False)
    c.on_connect = on_connect
    c.on_disconnect = on_disconnect
    c.on_message = on_message
    c.reconnect_delay_set(1, 30)
    if MQTT_USER:
        c.username_pw_set(MQTT_USER, MQTT_PASSWORD)
    return c


def main():
    con = amis_db.connect()
    log.info("Datenbank: %s", amis_db.DB_PATH)
    client = make_client()
    signal.signal(signal.SIGTERM, lambda *a: stop.set())
    signal.signal(signal.SIGINT, lambda *a: stop.set())
    client.connect_async(MQTT_HOST, MQTT_PORT, keepalive=30)
    client.loop_start()
    warned = False
    try:
        while not stop.wait(FLUSH_SECONDS):
            flush(con)
            quiet = time.monotonic() - last_msg
            if quiet > WARN_AFTER and not warned:
                log.warning("Seit %d s keine Messwerte vom AMIS-Reader", quiet)
                warned = True
            elif quiet <= WARN_AFTER and warned:
                log.info("Messwerte kommen wieder an")
                warned = False
    finally:
        client.loop_stop()
        client.disconnect()
        flush(con)
        con.close()
        log.info("Beendet")


if __name__ == "__main__":
    main()
