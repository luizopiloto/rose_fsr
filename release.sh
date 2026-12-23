#!/usr/bin/env bash
# Monta o pacote portátil do release:
#   target/pkg/rose-fsr-<versão>-linux-x86_64.tar.gz (+ .sha256)
#
# Compila com cargo-zigbuild contra a glibc 2.34, para rodar em distros mais
# antigas que a desta máquina (um build comum pega a glibc instalada). Precisa
# do zig e do cargo-zigbuild (cargo install cargo-zigbuild).
set -euo pipefail
cd "$(dirname "$0")"
VER=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
TARGET=x86_64-unknown-linux-gnu
GLIBC=2.34
NAME=rose-fsr-$VER-linux-x86_64
B=target/$TARGET/release
P=target/pkg/$NAME

cargo zigbuild --release --target "$TARGET.$GLIBC"
rm -rf target/pkg
mkdir -p "$P/layer" "$P/licenses"
install -s -m755 "$B/rose-fsr" "$B/rose-fsr-gui" "$P/"
install -s -m644 "$B/librose_fsr_layer.so" "$P/layer/"
install -m644 crates/layer/VkLayer_rose_fsr.json "$P/layer/"
install -m644 crates/gui/assets/icon.png "$P/rose-fsr.png"
install -m644 README.md LICENSE THIRD-PARTY-NOTICES.md "$P/"
install -m644 crates/gui/assets/fonts/OFL.txt "$P/licenses/OFL.txt"
python3 tools/third_party_licenses.py "$P/licenses/THIRD-PARTY-LICENSES.txt"

tar -C target/pkg --owner=0 --group=0 --numeric-owner --sort=name -czf "target/pkg/$NAME.tar.gz" "$NAME"
(cd target/pkg && sha256sum "$NAME.tar.gz" > "$NAME.tar.gz.sha256")
echo "ok: target/pkg/$NAME.tar.gz"
