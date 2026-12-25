#!/usr/bin/env bash
# Prepare the optional offline importer. No project checkout is needed at runtime.
set -euo pipefail
umask 077

root=${KIRIKA_HOME:-"${XDG_DATA_HOME:-$HOME/.local/share}/kirika"}
dest=${1:-"$root/import"}
for command in ffmpeg curl tar sha256sum; do
    command -v "$command" >/dev/null || { echo "Missing $command" >&2; exit 1; }
done
# The installed binary passes the bundled catalog as the second argument.
# In a checkout read the same simple, quoted [import] fields without eval.
catalog=${2:-$(cat "$(dirname "${BASH_SOURCE[0]}")/../models.toml")}
declare -A assets
section=false
assignment='^([a-z0-9_]+) = "([^"]+)"$'
while IFS= read -r line; do
    if [[ $line == '[import]' ]]; then
        section=true
    elif [[ $line == '['* ]]; then
        section=false
    elif $section && [[ $line =~ $assignment ]]; then
        assets[${BASH_REMATCH[1]}]=${BASH_REMATCH[2]}
    fi
done <<< "$catalog"

mkdir -p "$dest"
cd "$dest"

verify() {
    [[ -f "$2" ]] && printf '%s  %s\n' "$1" "$2" | sha256sum --check --status
}

download() {
    if verify "$3" "$2"; then return; fi
    curl -fL --retry 4 --retry-all-errors --connect-timeout 30 --speed-limit 2048 \
        --speed-time 60 -C - -o "$2" "$1"
    verify "$3" "$2" || { echo "Checksum mismatch. Move aside $PWD/$2 and retry." >&2; exit 1; }
}

# Keep the importer's private CPU runtime out of the server's library search
# path and leave existing model files in place.
version=1.32.0
case "$(uname -m)" in
    x86_64) arch=x64; digest=bb169b7e374731730d2ae406fb39de7be4b315f413a9132efe896261c31bb503 ;;
    aarch64) arch=aarch64; digest=81a46251dd90da4122f4b9ceb4433f836fbc79ee1eddffca7c09033af81a1939 ;;
    *) echo "No bundled ONNX Runtime for $(uname -m)" >&2; exit 1 ;;
esac
runtime="onnxruntime-linux-$arch-$version"
download "https://github.com/microsoft/onnxruntime/releases/download/v$version/$runtime.tgz" \
    "$runtime.tgz" "$digest"
mkdir -p onnxruntime
tar -xzf "$runtime.tgz" -C onnxruntime --strip-components=1 \
    "$runtime/lib" "$runtime/LICENSE" "$runtime/ThirdPartyNotices.txt"

model=${assets[sense_archive]}
recognizer=${assets[recognizer]}
tokens=${assets[tokens]}
if ! verify "${assets[recognizer_sha256]}" "$recognizer" ||
   ! verify "${assets[tokens_sha256]}" "$tokens"; then
    download "${assets[sense_source]}/$model.tar.bz2" "$model.tar.bz2" "${assets[sense_sha256]}"
    tar -xjf "$model.tar.bz2" --strip-components=1 "$model/$recognizer" "$model/$tokens" "$model/LICENSE"
fi
vad=${assets[vad]}
if ! verify "${assets[vad_sha256]}" "$vad"; then
    download "${assets[vad_url]}" "$vad.part" "${assets[vad_sha256]}"
    mv "$vad.part" "$vad"
fi
echo "Kirika voice analysis tools are ready in $PWD"
