#!/bin/sh
set -eu
echo "930c38b5bce7c0ae99701c1f6ef3057c52f3f385d938e1397a3e05561c7df5de  $BLAZE_JAR" | shasum -a 256 -c -
javac -proc:none -cp "$BLAZE_JAR" -d . "$HARNESS/BlazeLubm.java"
cargo build --locked --release --manifest-path "$HARNESS/../../Cargo.toml"
for engine in s3graph oxigraph; do
    cargo build --locked --release --manifest-path "$HARNESS/Cargo.toml" --features "$engine"
done
"$CARGO_TARGET_DIR/release/s3graph" build snapshot common.nt > sizes.json
"$CARGO_TARGET_DIR/release/oxi-lubm" load > oxi-count.txt
java -Xmx384m -Dlog4j.configuration="file:$HARNESS/log4j.properties" -cp ".:$BLAZE_JAR" BlazeLubm load > blaze-count.txt
cat blaze-count.txt oxi-count.txt
