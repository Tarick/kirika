#!/usr/bin/env bash
# Prepare the optional offline importer. No project checkout is needed at runtime.
set -euo pipefail
umask 077

root=${KIRIKA_HOME:-"${XDG_DATA_HOME:-$HOME/.local/share}/kirika"}
dest=${1:-"$root/import"}
for command in ffmpeg curl tar sha256sum; do
    command -v "$command" >/dev/null || { echo "Missing $command" >&2; exit 1; }
done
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

# Only import-voice loads this private CPU runtime. Keep it out of the
# server's library search path and leave existing model files in place.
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

model=sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8-2024-07-17
if ! verify c71f0ce00bec95b07744e116345e33d8cbbe08cef896382cf907bf4b51a2cd51 model.int8.onnx ||
   ! verify f449eb28dc567533d7fa59be34e2abca8784f771850c78a47fb731a31429a1dc tokens.txt; then
    download "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/$model.tar.bz2" \
        "$model.tar.bz2" 7d1efa2138a65b0b488df37f8b89e3d91a60676e416f515b952358d83dfd347e
    tar -xjf "$model.tar.bz2" --strip-components=1 "$model/model.int8.onnx" "$model/tokens.txt" "$model/LICENSE"
fi
vad=2623a2953f6ff3d2c1e61740c6cdb7168133479b267dfef114a4a3cc5bdd788f
if ! verify "$vad" silero-v5.onnx; then
    download https://raw.githubusercontent.com/snakers4/silero-vad/v5.1.2/src/silero_vad/data/silero_vad.onnx \
        silero-v5.onnx.part "$vad"
    mv silero-v5.onnx.part silero-v5.onnx
fi
echo "Kirika voice analysis tools are ready in $PWD"
