# AMIS-Reader → MQTT → Raspberry Pi

Der AMIS-Reader (`10.0.0.99`) schickt jede Sekunde seine Messwerte per MQTT an
den Pi `depot.local` (`10.0.0.59`). Dort speichert ein Logger sie lückenlos in
SQLite; eine kleine API liefert sie im Heimnetz aus. Der PC muss dafür nicht
mehr laufen.

```
AMIS-Reader --MQTT (Port 1883, mit Passwort)--> Mosquitto auf dem Pi
   Mosquitto --(Benutzer "logger")--> amis-logger --> /home/pi/amis/amis.db
   amis-api (Port 8001) liest die Datenbank
```

Lückenlos: Der Logger ist beim Broker mit fester Sitzung angemeldet (QoS 1)
und bestätigt jede Nachricht erst, wenn sie in der Datenbank steht. Ist er weg
(Neustart, Update, Absturz), hält Mosquitto bis zu 200.000 Nachrichten (gut
2 Tage) zurück und liefert sie nach. Das Passwort des Benutzers `logger`
erzeugt `install.sh` zufällig und legt es in `/etc/amis.env` ab (nur root).

Die AMIS-Firmware verbindet sich nach einem Abbruch (z. B. WLAN-Störung) nicht
immer neu mit dem Broker. Deshalb überwacht der Logger MQTT:

- **Ersatzabfrage:** Kommt 5 s nichts per MQTT, holt er die Werte alle 0,4 s
  direkt von `http://10.0.0.99/rest` (überlappend, je 1,5 s Wartezeit).
  Doppelte Sekunden verwirft die Datenbank.
- **Automatischer Neustart:** Schweigt MQTT 2 Minuten, obwohl der AMIS per REST
  antwortet und der Logger mit dem Broker verbunden ist, startet er den AMIS neu
  (wie der Knopf „Neustart“ im Webinterface, per WebSocket). Danach mindestens
  30 Minuten Pause bis zum nächsten automatischen Neustart.
- Einstellbar in `/etc/amis.env`: `FALLBACK_AFTER` (5), `RESTART_AFTER`
  (120, 0 = aus), `RESTART_COOLDOWN` (1800), `AMIS_HOST` (10.0.0.99, leer = aus).

Lücken entstehen nur, wenn der AMIS weder per MQTT noch per REST erreichbar ist
(Ausfall von Pi, WLAN oder AMIS), während eines AMIS-Neustarts (~30 s) und nach
einem Neustart von Mosquitto. `install.sh` startet Mosquitto deshalb nur neu,
wenn sich dessen Konfiguration ändert.

AMIS-Reader von Hand neu starten: `ssh pi@10.0.0.59 amis-neustart`

## Bestandteile

Ein Rust-Programm `amis` (statisch gebaut für den Pi Zero, ARMv6) mit drei
Unterbefehlen:

| Aufruf | Zweck |
|---|---|
| `amis logger` (`src/logger.rs`) | Dienst `amis-logger`: MQTT-Topic `amis/zaehler` → SQLite, schreibt alle 10 s gesammelt |
| `amis api` (`src/api.rs`, `src/web/index.html`) | Dienst `amis-api`: Webseite und HTTP-API auf Port 8001 |
| `amis loeschen` (`src/loeschen.rs`) | Befehl `amis-loeschen`: löscht alte Daten, zeigt freien Speicher |

`src/db.rs` enthält die gemeinsamen Datenbank-Funktionen, `deploy/` die
Mosquitto-Konfiguration, die systemd-Dienste und `install.sh`. Die Werkzeuge
(Rust, zig, cargo-zigbuild) stehen in `mise.toml`.

Zeitbasis: Der AMIS-Reader liefert die Ortszeit des Zählers als Sekunden seit
1970. Ein Tag beginnt um 00:00 Zählerzeit, wie in den bisherigen CSV-Dateien.

## Installieren / aktualisieren (aus WSL Ubuntu)

```bash
cd ~/amis-reader/pi
./deploy.sh
```

Baut `amis` für den Pi, kopiert es nach `/opt/amis` und führt
`deploy/install.sh` aus. Prüfen und testen am PC:
`mise exec -- cargo clippy --all-targets && mise exec -- cargo test`.

Passwort für den AMIS-Reader am Broker anlegen oder ändern (fragt zweimal):

```bash
ssh -t pi@10.0.0.59 'sudo mosquitto_passwd /etc/mosquitto/passwd amis && sudo systemctl restart mosquitto'
```

Einstellungen im AMIS-Webinterface (`http://10.0.0.99` → MQTT):
MQTT aktiv ✔, Broker `10.0.0.59`, Port `1883`, User `amis`, Passwort wie oben,
Client ID `amis-reader`, QoS `1`, Retain aus, Publish-Intervall `1`,
publish `amis/zaehler`, Last Will `amis/status`.

## Daten abrufen

| Adresse | Liefert |
|---|---|
| http://depot.local:8001/ | Webseite: Diagramme Saldo und Tagesbezug/-speisung (00–24 Uhr), Liste der Tage mit Papierkorb, Befehle |
| http://depot.local:8001/api/verlauf/2026-11-09 | Tagesverlauf in 30-s-Schritten (Daten der Diagramme) |
| `DELETE` http://depot.local:8001/api/tag/2026-11-09 | einen Tag löschen (heute und gestern nie) |
| http://depot.local:8001/api/tage | alle Tage mit Anzahl Sekunden und Lücken |
| http://depot.local:8001/api/tag/2026-11-09.csv | Tagesdatei wie bisher (`Zeit;Bezug;Speisung;…`) |
| http://depot.local:8001/api/tag/2026-11-09.json | Tageswerte als JSON |
| http://depot.local:8001/api/tageszeit/2026-11-27/12:30:00 | Zählerstände der nächstgelegenen Sekunde als Text `Datum;Zeit;Bezug kWh;Einspeisung kWh`, z. B. `2026-11-27;12:30:00;67357.883;40085.823` (Zeit auch `hh:mm`) |
| http://depot.local:8001/api/aktuell | letzter Messwert |
| http://depot.local:8001/api/status | freier RAM, freier Platz SD-Karte, Datenbankgröße |

Tagesdatei am Windows-PC speichern (PowerShell):

```powershell
curl.exe -o C:\so\strom\2026-11-09.csv http://depot.local:8001/api/tag/2026-11-09.csv
```

## Alte Daten löschen

```bash
ssh -t pi@10.0.0.59 amis-loeschen 2026-01-01
```

Löscht alles **vor** dem 1.1.2026 (fragt vorher nach) und zeigt danach den
freien Speicher. Heute und gestern werden nie gelöscht. Ohne Datum zeigt
`amis-loeschen` nur den Speicherstand.

## PV-Werte im Diagramm (SolaX-Cloud)

`amis api` holt zusätzlich die Leistung des Wechselrichters aus der SolaX-Cloud
(`src/pv.rs`) und zeigt sie nur in den Diagrammen, ohne eigene API-Adresse:
PV (`acpower`), PV Ost (`powerdc1`), PV West (`powerdc2`) im Saldo-Diagramm,
PV-Ertrag heute (`yieldtoday`) im Diagramm Tagesbezug/-speisung.

- abgefragt wird nur zwischen Sonnenauf- und -untergang (täglich von
  api.sunrise-sunset.org, Standort 4522 Sierning; `PV_LAT`/`PV_LON`)
- Takt: `uploadTime` + 5 min + 10 s, also alle 5 min kurz nach dem neuen Wert
- gemerkt wird nur der laufende Tag (`/home/pi/amis/pv-heute.json`)
- Zugang nur auf dem Pi in `/etc/amis-pv.env` (root, 600):
  `SOLAX_TOKEN=…` und `SOLAX_SN=…`; fehlt die Datei, gibt es keine PV-Linie

## Protokoll und Netzwache

- **Protokoll:** bleibt auf der SD-Karte (übersteht Neustarts; Raspberry Pi OS
  hält es sonst nur im RAM). Am 1. jedes Monats um 00:00 löscht
  `amis-protokoll.timer` das Protokoll des Vormonats; Obergrenze 200 MB.
- **Netzwache** (`amis-netzwache.timer`, jede Minute): Ist der Router 5 bzw.
  10 Minuten nicht erreichbar, wird das WLAN neu verbunden; nach 15 Minuten
  startet der Pi neu (nur wenn er schon 30 Minuten läuft). Gegen ein
  eingefrorenes System hilft zusätzlich der eingebaute Watchdog (1 min).

Protokoll ansehen (z. B. seit dem letzten Neustart bzw. vom vorigen Start):

```bash
ssh pi@10.0.0.59 journalctl -b -o short-iso --no-pager -p warning
ssh pi@10.0.0.59 journalctl -b -1 -o short-iso --no-pager -n 100
ssh pi@10.0.0.59 journalctl -u amis-netzwache -o short-iso --no-pager
```

## Kontrolle

```bash
ssh pi@10.0.0.59 'systemctl status mosquitto amis-logger amis-api --no-pager; journalctl -u amis-logger -n 20 --no-pager'
ssh pi@10.0.0.59 'sudo sh -c ". /etc/amis.env; mosquitto_sub -u \$MQTT_USER -P \$MQTT_PASSWORD -t amis/zaehler -v -C 3"'
```
