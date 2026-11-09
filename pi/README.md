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

Lückenlos: Der Logger ist beim Broker mit fester Sitzung angemeldet (QoS 1).
Ist er kurz weg (Neustart, Update), hält Mosquitto bis zu 200.000 Nachrichten
(gut 2 Tage) zurück und liefert sie nach. Das Passwort des Benutzers `logger`
erzeugt `install.sh` zufällig und legt es in `/etc/amis.env` ab (nur root).
Lücken entstehen nur, wenn der Pi selbst oder das WLAN ausfällt – der
AMIS-Reader puffert nicht.

## Bestandteile

| Datei | Zweck |
|---|---|
| `amis_logger.py` | Dienst `amis-logger`: MQTT-Topic `amis/zaehler` → SQLite, schreibt alle 10 s gesammelt |
| `amis_api.py` | Dienst `amis-api`: HTTP-API auf Port 8001 (nur lesend) |
| `amis_loeschen.py` | Befehl `amis-loeschen`: löscht alte Daten, zeigt freien Speicher |
| `amis_db.py` | gemeinsame Datenbank-Funktionen |
| `deploy/` | Mosquitto-Konfiguration, systemd-Dienste, `install.sh` |

Zeitbasis: Der AMIS-Reader liefert die Ortszeit des Zählers als Sekunden seit
1970. Ein Tag beginnt um 00:00 Zählerzeit, wie in den bisherigen CSV-Dateien.

## Installieren / aktualisieren (aus WSL Ubuntu)

```bash
cd ~/amis-reader
rsync -a --delete --exclude __pycache__ pi/ pi@10.0.0.59:/tmp/amis/
ssh -t pi@10.0.0.59 'sudo rsync -a --delete /tmp/amis/ /opt/amis/ && sudo sh /opt/amis/deploy/install.sh'
```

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
| http://depot.local:8001/ | Übersicht mit Links |
| http://depot.local:8001/api/tage | alle Tage mit Anzahl Sekunden und Lücken |
| http://depot.local:8001/api/tag/2026-11-09.csv | Tagesdatei wie bisher (`Zeit;Bezug;Speisung;…`) |
| http://depot.local:8001/api/tag/2026-11-09.json | Tageswerte als JSON |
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

## Kontrolle

```bash
ssh pi@10.0.0.59 'systemctl status mosquitto amis-logger amis-api --no-pager; journalctl -u amis-logger -n 20 --no-pager'
ssh pi@10.0.0.59 'sudo sh -c ". /etc/amis.env; mosquitto_sub -u \$MQTT_USER -P \$MQTT_PASSWORD -t amis/zaehler -v -C 3"'
```
