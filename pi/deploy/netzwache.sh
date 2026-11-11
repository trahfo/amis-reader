#!/bin/sh
# Jede Minute (amis-netzwache.timer): ist der Router erreichbar?
# Nach 5 und 10 Minuten ohne Router: WLAN neu verbinden.
# Ab 15 Minuten: Pi neu starten - aber nur, wenn er schon 30 Minuten laeuft,
# damit er bei einem laengeren Router-Ausfall nicht staendig neu startet.
state=/run/amis-netzwache
gw=$(ip -4 route show default | awk '{print $3; exit}')
if [ -n "$gw" ] && ping -c 3 -W 3 -q "$gw" >/dev/null 2>&1; then
  if [ -s "$state" ]; then
    echo "Router wieder erreichbar (war $(cat "$state") min weg)"
  fi
  rm -f "$state"
  exit 0
fi
n=$(( $(cat "$state" 2>/dev/null || echo 0) + 1 ))
echo "$n" > "$state"
echo "Router ${gw:-?} seit $n min nicht erreichbar"
up=$(cut -d. -f1 /proc/uptime)
if [ "$n" -eq 5 ] || [ "$n" -eq 10 ]; then
  echo "Verbinde WLAN neu"
  if command -v nmcli >/dev/null 2>&1; then
    nmcli radio wifi off
    sleep 5
    nmcli radio wifi on
  else
    ip link set wlan0 down
    sleep 5
    ip link set wlan0 up
  fi
elif [ "$n" -ge 15 ] && [ "$up" -gt 1800 ]; then
  echo "Starte den Pi neu"
  systemctl reboot
fi
