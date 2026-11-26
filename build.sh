#!/usr/bin/env bash
# Construit les exécutables Linux et Windows dans dist/.
# Prérequis : rustup target add x86_64-pc-windows-gnu ; apt install gcc-mingw-w64-x86-64
set -euo pipefail
cd "$(dirname "$0")"

cargo build --release
cargo build --release --target x86_64-pc-windows-gnu

rm -rf dist && mkdir -p dist/linux dist/windows
cp target/release/image_decomposition target/release/image_decomposition_cli dist/linux/
cp target/x86_64-pc-windows-gnu/release/image_decomposition.exe \
   target/x86_64-pc-windows-gnu/release/image_decomposition_cli.exe dist/windows/

(cd dist/linux && tar czf ../image_decomposition-linux-x86_64.tar.gz *)
(cd dist/windows && zip -q -9 ../image_decomposition-windows-x86_64.zip *)
ls -lh dist
