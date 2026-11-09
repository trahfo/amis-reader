#!/bin/sh
# Baut das Programm fuer den Pi Zero (ARMv6) und installiert es dort.
# Aufruf aus WSL Ubuntu:  cd ~/amis-reader/pi && ./deploy.sh
set -eu
PI="${PI:-pi@10.0.0.59}"
TARGET="${TARGET:-arm-unknown-linux-musleabihf}"
cd "$(dirname "$0")"

echo "== Baue fuer $TARGET"
mise exec -- cargo zigbuild --release --target "$TARGET"

STAGE=$(mktemp -d)
trap 'rm -rf "$STAGE"' EXIT
chmod 755 "$STAGE"  # mktemp legt 700 an; /opt/amis muss fuer den Benutzer pi lesbar sein
cp "target/$TARGET/release/amis" "$STAGE/amis"
cp -r deploy "$STAGE/deploy"

echo "== Kopiere nach $PI"
rsync -a --delete "$STAGE/" "$PI:/tmp/amis/"
# shellcheck disable=SC2029
ssh "$PI" 'sudo rsync -a --delete --chown=root:root /tmp/amis/ /opt/amis/ && sudo sh /opt/amis/deploy/install.sh'
