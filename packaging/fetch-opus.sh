#!/usr/bin/env bash
# Fetch the Opus release tarball that RADE's build compiles its vocoder from,
# so the build does not have to reach downloads.xiph.org itself.
#
#   packaging/fetch-opus.sh DIR
#
# Puts opus-<version>.tar.gz in DIR (unless a good copy is already there),
# checks its SHA-256, and prints its path. Under GitHub Actions it also sets
# SDROXIDE_OPUS_TARBALL for the later steps; elsewhere, export that yourself.
# crates/sdroxide-rade/build.rs hands the file to rade_c as OPUS_URL with the
# same hash, and nothing is downloaded.
#
# Why: Xiph's hosts have outages — one failed the Windows release on
# 2026-11-30 with "Connection timed out". The copy attached to this
# repository's `opus-model` release is tried first, Xiph second. (That release
# also still carries the neural model rade_c's older Opus snapshot fetched,
# which rebuilds of 1.8.x and earlier need.)
#
# Version and hash are the ones rade_c pins (RADE_OPUS_VERSION /
# RADE_OPUS_SHA256 in vendor/rade_c/cmake/BuildOpus.cmake), and OPUS_SHA256 in
# crates/sdroxide-rade/build.rs must match. When the submodule moves to another
# Opus, update all three and upload the new tarball to the release.
set -euo pipefail

VERSION=1.6.1
SHA256=6ffcb593207be92584df15b32466ed64bbec99109f007c82205f0194572411a1
NAME=opus-$VERSION.tar.gz
URLS=(
  "https://github.com/dividebysandwich/sdroxide/releases/download/opus-model/$NAME"
  "https://downloads.xiph.org/releases/opus/$NAME"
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
  echo "Opus $VERSION already in place" >&2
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
    echo "::error::$NAME unavailable from every source" >&2
    exit 1
  fi
fi

if [[ -n ${GITHUB_ENV-} ]]; then
  echo "SDROXIDE_OPUS_TARBALL=$file" >> "$GITHUB_ENV"
fi
echo "$file"
