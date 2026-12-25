#!/bin/sh
# Build benchmark-only dependencies outside the published package.
set -eu
cd "$(dirname "$0")/../.."
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-"$PWD/target"}
case "$CARGO_TARGET_DIR" in
    /*) ;;
    *) export CARGO_TARGET_DIR="$PWD/$CARGO_TARGET_DIR" ;;
esac
profile=${PROFILE:-release}
case "$profile" in
    release) bin=release ;;
    dev) bin=debug ;;
    *) echo "Expected PROFILE=dev or release" >&2; exit 2 ;;
esac
build() { cargo build --profile "$profile" --locked "$@"; }
build --bin s3graph --example overlap
build --manifest-path benches/native/Cargo.toml
for option in "$@"; do
    case "$option" in
        --oxigraph)
            build --manifest-path benches/native/oxigraph/Cargo.toml
            build --manifest-path benches/lubm/Cargo.toml --features oxigraph --bin oxi-lubm
            ;;
        --lubm)
            build --manifest-path benches/lubm/Cargo.toml --features trace --bin sg-lubm
            ;;
        --dkg)
            cargo bench --profile "$profile" --locked --bench dkg_get --no-run
            ;;
        *) echo "Options are --lubm --oxigraph --dkg" >&2; exit 2 ;;
    esac
done
echo "$CARGO_TARGET_DIR/$bin/bench-run"
