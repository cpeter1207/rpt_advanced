#!/bin/sh
# Stage the published shared libraries and Amy Low voice used by the Sherpa worker.
set -eu

stage=$1
cache=${RPTADV_SHERPA_ASSET_CACHE:-"$stage/archives"}
mkdir -p "$stage/sherpa-runtime" "$stage/amy-low" "$cache"

case $(uname -m) in
    x86_64)
        sherpa_platform=x64-shared
        sherpa_sha=898e710a00ae0ed64e82d8696f65e40969e18c65e664b41fa80c52c4d865bd33
        phonemizer_platform=x64
        phonemizer_sha=609569420d356f561e13ee6d52ed0edf7dcae225ea498f4cc68587c11d6d295c
        ;;
    aarch64)
        sherpa_platform=aarch64-shared-cpu
        sherpa_sha=e67c22b1d06a20cd5e1577d14be2d80d9be7cf555dc0732b9af3dbc37843a5dc
        phonemizer_platform=arm64
        phonemizer_sha=aad9f2bbf74b28e34f30f840409b83134e0400ea879d06f87c2c249bec4f987e
        ;;
    *) echo "Unsupported native architecture for the Sherpa controller worker" >&2; exit 1 ;;
esac
sherpa="sherpa-onnx-v2.0.3-linux-$sherpa_platform-lib"
phonemizer="piper-phonemize-v1.5.9-linux-$phonemizer_platform-shared-lib"
amy=vits-piper-en_US-amy-low
amy_sha=c70f5284a09a7fd4ed203b39b2ff51cac1432b422b852eb647b481dade3cf639

fetch() {
    archive="$cache/$1.tar.bz2"
    if test ! -f "$archive"; then
        part=$(mktemp "$cache/.download.XXXXXXXX")
        trap 'rm -f -- "$part"' EXIT HUP INT TERM
        curl -q --fail --silent --show-error --location --retry 2 --max-time 180 \
            "$2/$1.tar.bz2" --output "$part"
        printf '%s  %s\n' "$3" "$part" | sha256sum --check --status
        mv -- "$part" "$archive"
        trap - EXIT HUP INT TERM
    fi
    printf '%s  %s\n' "$3" "$archive" | sha256sum --check --status
}

sherpa_assets=https://github.com/k2-fsa/sherpa-onnx/releases/download
fetch "$sherpa" "$sherpa_assets/v2.0.3" "$sherpa_sha"
fetch "$phonemizer" "https://github.com/csukuangfj/piper-phonemize/releases/download/v1.5.9" "$phonemizer_sha"
fetch "$amy" "$sherpa_assets/tts-models" "$amy_sha"

fetch espeak-ng-data "$sherpa_assets/tts-models" 4135ccf82e1f40613491c0874d4945ae9e9c7840933d8e25a6f9e003d9ebf533
tar -xjf "$cache/espeak-ng-data.tar.bz2" -C "$stage" espeak-ng-data

for library in libsherpa-onnx-c-api.so libonnxruntime.so; do
    tar -xOf "$cache/$sherpa.tar.bz2" "$sherpa/lib/$library" \
        > "$stage/sherpa-runtime/$library"
done
tar -xOf "$cache/$phonemizer.tar.bz2" lib/libpiper_phonemize_core.so \
    > "$stage/sherpa-runtime/libpiper_phonemize_core.so"
tar -xOf "$cache/$amy.tar.bz2" "$amy/en_US-amy-low.onnx" > "$stage/amy-low/amy-low.sherpa.onnx"
tar -xOf "$cache/$amy.tar.bz2" "$amy/en_US-amy-low.onnx.json" > "$stage/amy-low/amy-low.sherpa.onnx.json"
tar -xOf "$cache/$amy.tar.bz2" "$amy/tokens.txt" > "$stage/amy-low/tokens.txt"
tar -xOf "$cache/$amy.tar.bz2" "$amy/MODEL_CARD" > "$stage/amy-low/MODEL_CARD"
