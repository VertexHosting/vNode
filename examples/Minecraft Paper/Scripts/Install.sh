#!/bin/bash
set -euo pipefail

data=/opt/minecraft-paper
eula=$data/eula.txt
[[ "$PAPER_SHA256" =~ ^[0-9a-f]{64}$ ]] || { echo "Invalid Paper SHA-256 checksum" >&2; exit 1; }
case "$PAPER_URL" in
    "https://fill-data.papermc.io/v1/objects/$PAPER_SHA256/"*.jar) ;;
    *) echo "Use a pinned PaperMC download URL matching PAPER_SHA256" >&2; exit 1 ;;
esac
if ! grep -Fxq 'eula=true' "$eula" 2>/dev/null && [[ "$ACCEPT_EULA" != true ]]; then
    echo "Review https://www.minecraft.net/eula and resolve the blueprint with ACCEPT_EULA=true" >&2
    exit 1
fi

export DEBIAN_FRONTEND=noninteractive
if ! command -v curl >/dev/null || ! /usr/bin/java -version 2>&1 | grep -Eq 'version "21([."]|$)'; then
    apt-get update
    apt-get install -y --no-install-recommends ca-certificates curl openjdk-21-jre-headless
fi

install -d -m 0755 "$data"
if ! grep -Fxq 'eula=true' "$eula" 2>/dev/null; then
    printf 'eula=true\n' > "$eula"
fi
if [[ ! -e "$data/server.properties" ]]; then
    install -m 0644 "$VNODE_ASSET_DIR/Configuration/Server.properties" "$data/server.properties"
fi

if printf '%s  %s\n' "$PAPER_SHA256" "$data/Server.jar" | sha256sum --check --status; then
    echo "The pinned Paper build is already installed"
    exit 0
fi
jar=$(mktemp "$data/.Paper.XXXXXXXX")
trap 'rm -f -- "$jar"' EXIT
curl --fail --silent --show-error --location --proto '=https' --proto-redir '=https' \
     --connect-timeout 10 --max-time 180 --max-filesize 157286400 --retry 2 --output "$jar" "$PAPER_URL"
printf '%s  %s\n' "$PAPER_SHA256" "$jar" | sha256sum --check --status
mv -f -- "$jar" "$data/Server.jar"
echo "Installed the pinned Paper build"
