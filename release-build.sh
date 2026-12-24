#!/bin/sh
# Build the release files into target/dist, without this computer's folder names in them.
set -e
cd "$(dirname "$0")"
V=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
CARGO=${CARGO_HOME:-$HOME/.cargo}
export RUSTFLAGS="--remap-path-prefix=$CARGO=/cargo --remap-path-prefix=$PWD=/kestrel --remap-path-prefix=$HOME=/home"
export CFLAGS="-ffile-prefix-map=$CARGO=/cargo -ffile-prefix-map=$HOME=/home"
export CXXFLAGS="$CFLAGS"
cargo build --release -p kestrel --target-dir target/dist-build
if grep -qaF "$HOME" target/dist-build/release/kestrel; then
    echo "The program still contains $HOME" >&2
    exit 1
fi
mkdir -p target/dist
NAME=kestrel-$V-linux-$(uname -m)
cp target/dist-build/release/kestrel "target/dist/$NAME"
(cd target/dist && sha256sum "$NAME" > "$NAME.sha256" && cat "$NAME.sha256")
