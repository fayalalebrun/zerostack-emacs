#!/usr/bin/env bash
# Run in the Linux development shell after cargo install --path . --debug.
set -euo pipefail

expected="$(uname -m)-unknown-linux-musl"
if [[ ${CARGO_BUILD_TARGET:-} != "$expected" ]]; then
    echo "Expected CARGO_BUILD_TARGET=$expected in the development shell" >&2
    exit 1
fi

bin=${1:-${CARGO_INSTALL_ROOT:-${CARGO_HOME:-$HOME/.cargo}}/bin/zerostack}
# A static PIE can have a dynamic section. It must not need a loader or a DSO.
headers=$(LC_ALL=C readelf -W -l -d "$bin")
if [[ $headers == *INTERP* || $headers == *'(NEEDED)'* ]]; then
    echo "$bin requires a dynamic loader or shared libraries" >&2
    exit 1
fi
env -i "$bin" --version
