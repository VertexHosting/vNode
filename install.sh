#!/usr/bin/env bash
# Release builds pin both values so an update cannot mix files from different tags.
set -euo pipefail

repo='VertexHosting/vNode'
version=''
private=false

fail() { printf 'vNode installation failed. %s\n' "$*" >&2; exit 1; }
confirm() {
    local answer
    read -r -p "$1 [Y/n] " answer || fail "An interactive terminal is required."
    [[ -z $answer || $answer == [Yy] || $answer == [Yy][Ee][Ss] ]]
}

fetch() {
    local file=$1
    if ! $private; then
        local release=latest/download code
        if [[ -n $version ]]; then release="download/$version"; fi
        code=$(curl -qsSL --proto '=https' --proto-redir '=https' --retry 3 --connect-timeout 15 \
            "https://github.com/$repo/releases/$release/$file" -o "$work/$file" -w '%{http_code}') ||
            fail "Could not reach GitHub while downloading $file."
        case $code in
            200) return ;;
            403|404)
                [[ $version != nightly ]] || fail "No public nightly available for $file yet. Retry after the main build finishes."
                private=true ;;
            *) fail "GitHub returned HTTP $code for $file." ;;
        esac
    fi
    command -v gh >/dev/null || fail "No accessible release for $repo. For private access install the GitHub CLI, run gh auth login and try again."
    local tags=()
    if [[ -n $version ]]; then tags+=("$version"); fi
    gh release download "${tags[@]}" --repo "$repo" --pattern "$file" --output "$work/$file" --clobber ||
        fail "Cannot download $file from $repo. Check gh auth status, repository access and that a stable release exists."
}

prepare_incus() {
    if command -v incus >/dev/null || [[ -S /var/lib/incus/unix.socket ]]; then
        echo 'Keeping the existing Incus installation.'
        return
    fi
    if ! command -v apt-get >/dev/null; then
        fail "Install Incus using your distribution's package manager, then run this installer again."
    fi
    confirm 'Install Incus from your configured APT repositories and enable its service?' ||
        fail 'Incus is required. No packages were installed.'
    "${root[@]}" apt-get update
    "${root[@]}" apt-get install -y incus ||
        fail 'No usable Incus package. See https://linuxcontainers.org/incus/docs/main/installing/'
    "${root[@]}" systemctl enable --now incus.service
    "${root[@]}" incus admin waitready --timeout 60
    local pools
    pools=$("${root[@]}" incus storage list local: --format csv -c n)
    if [[ -z $pools ]] && confirm 'Initialize local Incus with its default storage and networking?'; then
        "${root[@]}" incus admin init --auto
    fi
}

main() {
    while (( $# )); do
        case $1 in
            --private) private=true ;;
            --nightly) version=nightly ;;
            *) break ;;
        esac
        shift
    done
    local unattended=false
    if (( $# )); then unattended=true; fi
    [[ $(uname -s) == Linux ]] || fail 'vNode needs Linux.'
    local arch tool
    case "$(uname -m)" in
        x86_64|amd64) arch=amd64 ;;
        aarch64|arm64) arch=arm64 ;;
        *) fail "Unsupported CPU $(uname -m). Use amd64 or arm64." ;;
    esac
    local root=()
    if (( EUID != 0 )); then
        root=(sudo)
        if $unattended; then root+=(-n); fi
    fi
    for tool in curl tar sha256sum awk systemctl "${root[@]}"; do
        command -v "$tool" >/dev/null || fail "Missing required command $tool."
    done
    [[ -d /run/systemd/system ]] || fail 'This installer requires a running systemd host.'
    work=$(mktemp -d)
    trap 'rm -rf -- "$work"' EXIT
    local archive="vnode-linux-$arch.tar.gz" checksum
    printf 'Downloading vNode %s for Linux %s from %s\n' "${version:-latest}" "$arch" "$repo"
    fetch SHA256SUMS
    fetch "$archive"
    checksum=$(awk -v name="$archive" '$2 == name {print $1}' "$work/SHA256SUMS")
    [[ $checksum =~ ^[0-9a-f]{64}$ ]] || fail 'Missing or invalid checksum.'
    (cd "$work" && printf '%s  %s\n' "$checksum" "$archive" | sha256sum -c -) ||
        fail 'Archive verification failed. Nothing was installed.'
    tar -xzf "$work/$archive" -C "$work" --no-same-owner vnode vnode-agent
    unset GH_TOKEN GITHUB_TOKEN
    "$work/vnode" help >/dev/null || fail 'The release cannot run on this system. Check glibc and temporary directory execution permissions.'
    if $unattended; then
        if [[ $1 != --help && $1 != -h ]] && ! command -v incus >/dev/null && [[ ! -S /var/lib/incus/unix.socket && " $* " != *" --incus-socket"* ]]; then
            fail 'Install Incus before unattended setup or use the guided installer.'
        fi
        "${root[@]}" "$work/vnode" install "$@" </dev/null
        return
    fi
    { exec 3<>/dev/tty; } 2>/dev/null || fail 'Run this command from an interactive terminal.'
    prepare_incus <&3
    "${root[@]}" "$work/vnode" install <&3
}

main "$@"
