#!/usr/bin/env bash
# Install what a -compat build needs on top of the bare Ubuntu 22.04 image.
# Run as root inside the container, from the checkout:
#
#   packaging/linux/install-compat-deps.sh          # the standard build
#   packaging/linux/install-compat-deps.sh soapy    # the -soapysdr build
#
# Shared by release.yml and reproducible.yml so the check builds with exactly
# what the release does. git and ca-certificates are not here: they have to be
# in place before the checkout that brings this script (see release.yml).
#
# curl is for rustup, wget for the Opus model download that RADE's autogen.sh
# did up to 1.8.x (rebuilds of those tags still need it), zstd for the cache archives, and build-essential also brings binutils
# (strip), dpkg-dev (dpkg-shlibdeps, which cargo-deb runs to compute the .deb's
# Depends) and the C++ compiler the vendored DRM receiver needs. Nothing about
# DRM is a *system* dependency: Dream, faad2 and the FFT are all built from
# source in-tree.
#
# The packages come from snapshot.ubuntu.com as the archive stood at the time
# of the commit being built, not from whatever jammy-updates has today: a newer
# gcc, clang or libc headers would make a rebuild months later differ from the
# release for no reason in the source. Every build of one commit therefore gets
# the same set, wherever and whenever it runs. (APT_SNAPSHOT overrides the
# timestamp, as YYYYMMDDTHHMMSSZ.)
set -euo pipefail

export DEBIAN_FRONTEND=noninteractive

if [[ -z "${APT_SNAPSHOT-}" ]]; then
  # safe.directory: in the container the checkout belongs to another uid.
  APT_SNAPSHOT=$(date -u -d "@$(git -c safe.directory="$PWD" log -1 --format=%ct)" +%Y%m%dT%H%M%SZ)
fi
# The image lists archive.ubuntu.com and security.ubuntu.com on amd64 and
# ports.ubuntu.com on arm64; the snapshot service serves all three, both
# architectures, under the one /ubuntu/ path. https, so this has to run after
# ca-certificates is in (release.yml installs it with git, before checkout).
sed -i -E "s#https?://(archive|security|ports)\.ubuntu\.com/ubuntu(-ports)?/?#https://snapshot.ubuntu.com/ubuntu/$APT_SNAPSHOT/#" \
  /etc/apt/sources.list
echo "apt snapshot: $APT_SNAPSHOT"
grep '^deb ' /etc/apt/sources.list
# snapshot.ubuntu.com has outages (502/503), for the index and the .debs
# alike. apt treats a failed index as a warning and carries on with none, so
# the install would report every package as missing: --error-on=any makes the
# failure an error. The install is retried as well; the .debs fetched before a
# failure stay in /var/cache/apt/archives, so each attempt only fetches what is
# still missing. Eight attempts with pauses growing to 5 minutes ride out
# ~25 minutes of outage.
#
# apt's own retries are switched off, so these are the only ones. jammy's apt
# (2.4) re-queues a failed fetch as a "delayed item", and after a burst of 503s
# that queue can jam for good: apt then logs "Tried to start delayed item ...,
# but failed" in a busy loop and never exits (1.2 million lines in the
# 2026-11-30 release run, until the job died; Debian #1111554 — apt 3.1.8 only
# quietened the message). `Acquire::Retries::Delay "false"` is no way out: it
# still re-queues the item through the same path, just due at once
# (acquire-worker.cc, HandleFailure). With no retries a failed .deb fails the
# attempt instead, after apt has fetched everything else it could. `timeout`
# bounds each attempt all the same, for any other way apt can hang; a killed
# attempt keeps what it fetched, partial files included, so a slow-but-moving
# snapshot (87 kB/s that day) still gets there over several attempts.
echo 'Acquire::Retries "0";' > /etc/apt/apt.conf.d/80-sdroxide-no-retries
retry() {
  local attempt
  for attempt in 1 2 3 4 5 6 7 8; do
    timeout --kill-after=1m 20m "$@" && return 0
    if [[ $attempt == 8 ]]; then
      echo "::error::snapshot.ubuntu.com unreachable for $APT_SNAPSHOT after 8 attempts: $*" >&2
      exit 1
    fi
    sleep $(( (attempt < 5 ? attempt : 5) * 60 ))
  done
}
retry apt-get update --error-on=any
retry apt-get install -y --no-install-recommends \
  curl wget zstd build-essential \
  libasound2-dev pkg-config cmake autoconf automake libtool libclang-dev \
  file desktop-file-utils
if [[ "${1-}" == "soapy" ]]; then
  retry apt-get install -y --no-install-recommends libsoapysdr-dev
fi
