#!/bin/sh
# Auf dem Pi ausfuehren: sudo sh /opt/amis/deploy/install.sh
# Den Broker nur neu starten, wenn sich seine Einstellungen aendern: der
# AMIS-Reader verbindet sich danach erst nach bis zu einer Minute neu und
# puffert nichts - jeder Broker-Neustart kostet also Messwerte.
set -eu
apt-get update -qq
apt-get install -y -qq mosquitto mosquitto-clients sqlite3

broker=""   # leer = nichts tun, reload = Passwoerter neu lesen, restart = neu starten
if ! cmp -s /opt/amis/deploy/amis-mosquitto.conf /etc/mosquitto/conf.d/amis.conf; then
  install -m 644 /opt/amis/deploy/amis-mosquitto.conf /etc/mosquitto/conf.d/amis.conf
  broker=restart
fi
if [ ! -f /etc/mosquitto/passwd ]; then
  touch /etc/mosquitto/passwd
fi
# eigener Broker-Zugang fuer den Logger mit Zufallspasswort (nur auf dem Pi)
if ! grep -q '^logger:' /etc/mosquitto/passwd || [ ! -f /etc/amis.env ]; then
  pw=$(head -c 24 /dev/urandom | base64 | tr -dc 'A-Za-z0-9')
  mosquitto_passwd -b /etc/mosquitto/passwd logger "$pw"
  printf 'MQTT_USER=logger\nMQTT_PASSWORD=%s\n' "$pw" > /etc/amis.env
  [ -n "$broker" ] || broker=reload
fi
chown mosquitto:mosquitto /etc/mosquitto/passwd
chmod 600 /etc/mosquitto/passwd
chmod 600 /etc/amis.env
chmod 755 /opt/amis /opt/amis/amis
install -m 644 /opt/amis/deploy/amis-logger.service /etc/systemd/system/
install -m 644 /opt/amis/deploy/amis-api.service /etc/systemd/system/
printf '#!/bin/sh\nexec /opt/amis/amis loeschen "$@"\n' > /usr/local/bin/amis-loeschen
printf '#!/bin/sh\nexec /opt/amis/amis neustart "$@"\n' > /usr/local/bin/amis-neustart
chmod 755 /usr/local/bin/amis-loeschen /usr/local/bin/amis-neustart
install -d -o pi -g pi /home/pi/amis

# Protokoll dauerhaft auf der SD-Karte, Vormonat wird am 1. geloescht
journald=""
install -d /etc/systemd/journald.conf.d
if ! cmp -s /opt/amis/deploy/90-amis-journald.conf /etc/systemd/journald.conf.d/90-amis.conf; then
  install -m 644 /opt/amis/deploy/90-amis-journald.conf /etc/systemd/journald.conf.d/90-amis.conf
  journald=restart
fi
# WLAN-Stromsparmodus aus (dauerhaft per NetworkManager, sofort per iw -
# ohne NetworkManager neu zu starten, das wuerde das WLAN kurz trennen)
if [ -d /etc/NetworkManager/conf.d ]; then
  install -m 644 /opt/amis/deploy/90-amis-wifi-powersave.conf /etc/NetworkManager/conf.d/90-amis-wifi-powersave.conf
fi
iw dev wlan0 set power_save off 2>/dev/null || true

for u in amis-protokoll.service amis-protokoll.timer amis-netzwache.service amis-netzwache.timer; do
  install -m 644 "/opt/amis/deploy/$u" /etc/systemd/system/
done

systemctl daemon-reload
if [ -n "$journald" ]; then
  systemctl restart systemd-journald
  journalctl --flush
fi
systemctl enable --now amis-protokoll.timer amis-netzwache.timer
systemctl enable mosquitto amis-logger amis-api
if ! systemctl is-active -q mosquitto; then
  systemctl start mosquitto
elif [ -n "$broker" ]; then
  echo "Broker: $broker"
  systemctl "$broker" mosquitto
fi
systemctl restart amis-logger amis-api
systemctl --no-pager --lines=0 status mosquitto amis-logger amis-api
