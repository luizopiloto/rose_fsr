#!/usr/bin/env bash
# Compila e monta dist/:
#   dist/rose-fsr                      (wrapper; use com rose-updater --exe)
#   dist/rose-fsr-gui                  (interface: configura e abre o jogo)
#   dist/rose-fsr-gui.desktop          (atalho para a interface; nome = app id da janela)
#   dist/rose-fsr.png                  (ícone)
#   dist/layer/librose_fsr_layer.so    (camada Vulkan)
#   dist/layer/VkLayer_rose_fsr.json   (manifesto)
set -euo pipefail
cd "$(dirname "$0")"
cargo build --release
mkdir -p dist/layer
install -m755 target/release/rose-fsr dist/rose-fsr
install -s -m755 target/release/rose-fsr-gui dist/rose-fsr-gui
install -m644 crates/gui/assets/icon.png dist/rose-fsr.png
rm -f dist/rose-fsr.desktop
cat > dist/rose-fsr-gui.desktop <<DESKTOP
[Desktop Entry]
Type=Application
Name=ROSE FSR
Comment=Abre o ROSE Online com geração de quadros
Exec="$(pwd)/dist/rose-fsr-gui"
Icon=$(pwd)/dist/rose-fsr.png
StartupWMClass=rose-fsr-gui
Terminal=false
Categories=Game;
DESKTOP
install -m644 target/release/librose_fsr_layer.so dist/layer/librose_fsr_layer.so
install -m644 crates/layer/VkLayer_rose_fsr.json dist/layer/VkLayer_rose_fsr.json
echo "ok: $(pwd)/dist"
