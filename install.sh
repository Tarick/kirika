#!/usr/bin/env bash
# Download a GitHub release into a private staging directory. The verified
# executable owns all persistent installation and removal decisions.
set -euo pipefail

install_kirika() (
    umask 077
    [[ $(uname -s) == Linux ]] || { echo 'Linux is required.' >&2; exit 1; }
    (( EUID != 0 )) || { echo 'Run as your desktop user without sudo.' >&2; exit 1; }
    local arg client='' interactive=1 arch asset version base tmp
    for arg in "$@"; do
        case "$arg" in
            --client) client='-client' ;;
            --yes|-y|--help|-h) interactive=0 ;;
        esac
    done
    case "$(uname -m)" in
        x86_64) arch=x86_64 ;;
        aarch64|arm64) arch=aarch64
            [[ -n $client ]] || { echo 'ARM64 releases require --client.' >&2; exit 1; } ;;
        *) echo "Unsupported architecture: $(uname -m)" >&2; exit 1 ;;
    esac
    asset="kirika${client}-linux-${arch}"
    version=${KIRIKA_VERSION:-latest}
    base="https://github.com/Tarick/kirika/releases"
    if [[ $version == latest ]]; then
        base="$base/latest/download"
    elif [[ $version =~ ^v[0-9]+\.[0-9]+\.[0-9]+([-+][a-zA-Z0-9.-]+)?$ ]]; then
        base="$base/download/$version"
    else
        echo 'Invalid KIRIKA_VERSION. Use a tag such as v0.1.0.' >&2; exit 1
    fi
    tmp=$(mktemp -d)
    trap 'rm -f -- "$tmp/$asset" "$tmp/SHA256SUMS"; rmdir -- "$tmp"' EXIT
    for arg in SHA256SUMS "$asset"; do
        curl -q --proto '=https' --proto-redir '=https' -fLsS --retry 3 -o "$tmp/$arg" "$base/$arg"
    done
    # Only check the selected basename. No paths from the sums file are opened.
    (cd "$tmp" && awk -v file="$asset" '$2==file && NF==2 {print $1 "  " file}' SHA256SUMS | sha256sum --check --strict)
    chmod 700 "$tmp/$asset"
    if (( interactive )) && [[ ! -t 0 ]]; then
        "$tmp/$asset" setup "$@" </dev/tty
    else
        "$tmp/$asset" setup "$@"
    fi
)

install_kirika "$@"

