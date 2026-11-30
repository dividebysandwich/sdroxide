#!/usr/bin/env bash
# Fetch the Opus neural model that RADE's Opus build needs, so the build does
# not have to reach media.xiph.org itself.
#
#   packaging/fetch-opus-model.sh DIR
#
# Puts opus_data-<sha256>.tar.gz in DIR (unless a good copy is already there),
# checks its SHA-256, and prints its path. Under GitHub Actions it also sets
# SDROXIDE_OPUS_MODEL for the later steps; elsewhere, export that yourself.
# crates/sdroxide-rade/build.rs hands the file to Opus's autogen.sh, which then
# skips its own download.
#
# Why: autogen.sh fetches the 183 MB model from media.xiph.org and nowhere
# else (downloads.xiph.org redirects to an OSUOSL mirror that does not carry
# the models), and media.xiph.org has outages — one failed the Windows release
# on 2026-11-30 with "Connection timed out". The copy attached to this
# repository's `opus-model` release is tried first, Xiph second.
#
# The hash is the one autogen.sh asks for in the Opus commit rade_c pins
# (vendor/rade_c/cmake/BuildOpus.cmake, OPUS_URL). When the submodule moves to
# an Opus with a different model, update it here and upload the new tarball to
# the release; until then the build just downloads from Xiph as it did before.
set -euo pipefail

SHA256=4ed9445b96698bad25d852e912b41495ddfa30c8dbc8a55f9cde5826ed793453
NAME=opus_data-$SHA256.tar.gz
URLS=(
  "https://github.com/dividebysandwich/sdroxide/releases/download/opus-model/$NAME"
  "https://media.xiph.org/opus/models/$NAME"
)

dir=${1:?usage: $0 DIR}
# On Windows (Git Bash, MSYS2) a D:/... path, which curl, cargo and CMake all
# read; RUNNER_TEMP comes in as D:\a\_temp.
if command -v cygpath > /dev/null; then dir=$(cygpath -m "$dir"); fi
mkdir -p "$dir"
file=$dir/$NAME

sha256() {
  if command -v sha256sum > /dev/null; then
    sha256sum "$1" | cut -d' ' -f1
  else
    shasum -a 256 "$1" | cut -d' ' -f1 # macOS
  fi
}

if [[ -f $file && $(sha256 "$file") == "$SHA256" ]]; then
  echo "Opus model already in place" >&2
else
  fetched=
  for attempt in 1 2 3; do
    for url in "${URLS[@]}"; do
      echo "Fetching $url" >&2
      if curl -fsSL --connect-timeout 20 --max-time 900 --retry 2 -o "$file.part" "$url" &&
        [[ $(sha256 "$file.part") == "$SHA256" ]]; then
        mv "$file.part" "$file"
        fetched=1
        break 2
      fi
      echo "  failed, or the checksum did not match" >&2
    done
    [[ $attempt == 3 ]] || sleep $((attempt * 30))
  done
  rm -f "$file.part"
  if [[ -z $fetched ]]; then
    echo "::error::Opus model $NAME unavailable from every source" >&2
    exit 1
  fi
fi

if [[ -n ${GITHUB_ENV-} ]]; then
  echo "SDROXIDE_OPUS_MODEL=$file" >> "$GITHUB_ENV"
fi
echo "$file"
