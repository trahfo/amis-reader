#!/bin/sh
# Auf dem Pi ausfuehren: sudo sh /opt/amis/deploy/install.sh
set -eu
apt-get update -qq
apt-get install -y -qq mosquitto mosquitto-clients python3-paho-mqtt sqlite3
install -m 644 /opt/amis/deploy/amis-mosquitto.conf /etc/mosquitto/conf.d/amis.conf
if [ ! -f /etc/mosquitto/passwd ]; then
  touch /etc/mosquitto/passwd
fi
# eigener Broker-Zugang fuer den Logger mit Zufallspasswort (nur auf dem Pi)
if ! grep -q '^logger:' /etc/mosquitto/passwd || [ ! -f /etc/amis.env ]; then
  pw=$(head -c 24 /dev/urandom | base64 | tr -dc 'A-Za-z0-9')
  mosquitto_passwd -b /etc/mosquitto/passwd logger "$pw"
  printf 'MQTT_USER=logger\nMQTT_PASSWORD=%s\n' "$pw" > /etc/amis.env
fi
chown mosquitto:mosquitto /etc/mosquitto/passwd
chmod 600 /etc/mosquitto/passwd
chmod 600 /etc/amis.env
install -m 644 /opt/amis/deploy/amis-logger.service /etc/systemd/system/
install -m 644 /opt/amis/deploy/amis-api.service /etc/systemd/system/
printf '#!/bin/sh\nexec /usr/bin/python3 /opt/amis/amis_loeschen.py "$@"\n' > /usr/local/bin/amis-loeschen
chmod 755 /usr/local/bin/amis-loeschen
install -d -o pi -g pi /home/pi/amis
systemctl daemon-reload
systemctl enable mosquitto amis-logger amis-api
systemctl restart mosquitto amis-logger amis-api
systemctl --no-pager --lines=0 status mosquitto amis-logger amis-api
