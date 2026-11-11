#!/bin/sh
# Am 1. jedes Monats (amis-protokoll.timer): Protokoll des Vormonats loeschen.
set -eu
journalctl --rotate
start=$(date -d "$(date +%Y-%m-01)" +%s)
age=$(( $(date +%s) - start + 1 ))
journalctl --vacuum-time="${age}s"
