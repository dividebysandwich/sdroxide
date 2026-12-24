#!/usr/bin/env bash
# Prepare a GitHub macOS runner for a release build, from the checkout:
#
#   packaging/macos/setup-build-env.sh 26.3          # the standard build
#   packaging/macos/setup-build-env.sh 26.3 soapy    # the -soapysdr build
#
# Shared by release.yml and reproducible.yml so the check builds with exactly
# what the release does. The argument is the Xcode version (MACOS_XCODE in
# release.yml): a runner image carries several, and its default moves with the
# image, so the one picked here is what fixes clang, the linker and the SDK.
#
# The Homebrew packages are what RADE's autotools-built Opus needs (cmake also
# drives rtl_433 and the others). Homebrew is told not to update itself first,
# so it installs the formula versions the runner image was made with rather
# than whatever is newest that day: with that, everything the build sees is
# named by the image version, which the .buildinfo records.
set -euo pipefail

xcode=${1:?usage: $0 XCODE_VERSION [soapy]}
variant=${2-}

app=""
for candidate in "/Applications/Xcode_$xcode.app" "/Applications/Xcode_$xcode.0.app"; do
  if [[ -d "$candidate" ]]; then
    app=$candidate
    break
  fi
done
if [[ -z "$app" ]]; then
  echo "::error::Xcode $xcode is not on this runner image. Installed:"
  ls -d /Applications/Xcode*.app
  exit 1
fi
sudo xcode-select -s "$app/Contents/Developer"
xcodebuild -version

export HOMEBREW_NO_AUTO_UPDATE=1 HOMEBREW_NO_INSTALL_UPGRADE=1 \
  HOMEBREW_NO_INSTALLED_DEPENDENTS_CHECK=1 HOMEBREW_NO_INSTALL_CLEANUP=1
brew install cmake autoconf automake libtool gnu-tar
if [[ "$variant" == "soapy" ]]; then
  brew install pkg-config
  if [[ "$(uname -m)" == "x86_64" ]]; then
    # Homebrew has no Intel bottles any more, so its soapysdr formula compiles
    # CMake, OpenSSL and Python first (45 minutes) and then fails to link that
    # Python over the runner image's own. All of it is for the Python bindings,
    # which sdroxide does not use: build the C++ library alone, from the same
    # release as the formula. Keep the version in step with the formula's: the
    # ABI version (0.9) is in the library name the binary asks for.
    #
    # The install name is the plain /usr/local/lib path, which is where both
    # Homebrew's symlink and a build from source are on a user's machine.
    soapy_version=0.9.0
    soapy_sha256=64f97c1ad241156fe299acb8902169019eab34517cd580b563968a43d7533509
    work=$(mktemp -d)
    curl -fsSL --retry 5 --retry-all-errors -o "$work/soapysdr.tar.gz" \
      "https://github.com/pothosware/SoapySDR/archive/refs/tags/soapy-sdr-$soapy_version.tar.gz"
    echo "$soapy_sha256  $work/soapysdr.tar.gz" | shasum -a 256 -c -
    tar -xzf "$work/soapysdr.tar.gz" -C "$work"
    cmake -S "$work/SoapySDR-soapy-sdr-$soapy_version" -B "$work/build" \
      -DCMAKE_BUILD_TYPE=Release \
      -DCMAKE_INSTALL_PREFIX=/usr/local \
      -DCMAKE_INSTALL_LIBDIR=lib \
      -DCMAKE_INSTALL_NAME_DIR=/usr/local/lib \
      -DSOAPY_SDR_EXTVER=release \
      -DENABLE_PYTHON2=OFF -DENABLE_PYTHON3=OFF -DENABLE_CSHARP=OFF \
      -DENABLE_LUAJIT=OFF -DENABLE_DOCS=OFF -DENABLE_TESTS=OFF
    cmake --build "$work/build" --parallel "$(sysctl -n hw.ncpu)"
    sudo cmake --install "$work/build"
    rm -rf "$work"
    # What soapysdr-sys looks it up with, so a problem shows here and not
    # halfway through the cargo build.
    echo "SoapySDR $(pkg-config --modversion SoapySDR), built from source"
  else
    brew install soapysdr
  fi
fi
