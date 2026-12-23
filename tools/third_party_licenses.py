#!/usr/bin/env python3
"""Gera THIRD-PARTY-LICENSES.txt: licenças dos crates embutidos nos binários.

Os executáveis do release embutem o código de cada crate de que dependem (e a
GUI, as fontes padrão do egui). As licenças deles (MIT, Apache-2.0, OFL, …)
pedem que o aviso acompanhe o binário; este script junta, para cada crate
ligado no alvo Linux, o texto dos arquivos de licença que vêm com ele.
Textos idênticos aparecem uma vez só, com a lista de quem os usa.

  python3 tools/third_party_licenses.py SAÍDA
"""

import hashlib
import json
import pathlib
import subprocess
import sys

TARGET = "x86_64-unknown-linux-gnu"
ROOT = pathlib.Path(__file__).resolve().parent.parent
PATTERNS = ("LICENSE", "LICENCE", "COPYING", "COPYRIGHT", "NOTICE", "UNLICENSE", "AUTHORS")


def linked_crates() -> set[tuple[str, str]]:
    """(nome, versão) dos crates ligados nos binários: dependências normais,
    sem as de build/teste e sem proc-macros (só rodam na compilação)."""
    out = subprocess.run(
        ["cargo", "tree", "--workspace", "-e", "normal", "--target", TARGET,
         "--prefix", "none", "--format", "{p}"],
        cwd=ROOT, check=True, capture_output=True, text=True,
    ).stdout
    crates = set()
    for line in out.splitlines():
        if "(proc-macro)" in line or not line.strip():
            continue
        name, ver = line.split()[:2]
        crates.add((name, ver.lstrip("v")))
    return crates


def license_files(crate_dir: pathlib.Path) -> list[pathlib.Path]:
    files = [p for p in crate_dir.iterdir()
             if p.is_file() and p.name.upper().startswith(PATTERNS)]
    # Fontes embutidas (epaint_default_fonts traz as licenças delas em fonts/).
    fonts = crate_dir / "fonts"
    if fonts.is_dir():
        files += [p for p in fonts.iterdir() if p.suffix == ".txt"]
    return sorted(files)


def main() -> int:
    out_path = pathlib.Path(sys.argv[1])
    meta = json.loads(subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--filter-platform", TARGET],
        cwd=ROOT, check=True, capture_output=True, text=True,
    ).stdout)
    members = set(meta["workspace_members"])
    pkgs = {(p["name"], p["version"]): p for p in meta["packages"] if p["id"] not in members}
    crates = sorted(c for c in linked_crates() if c in pkgs)

    texts: dict[str, tuple[str, list[str]]] = {}
    index, missing = [], []
    for key in crates:
        p = pkgs[key]
        label = f"{p['name']} {p['version']}"
        index.append(f"{label:40} {p.get('license') or p.get('license_file') or '?'}")
        files = license_files(pathlib.Path(p["manifest_path"]).parent)
        if not files:
            authors = ", ".join(p.get("authors") or []) or "?"
            missing.append(f"{label} ({p.get('license')}; autores: {authors})")
        for f in files:
            t = f.read_text(encoding="utf-8", errors="replace").strip()
            h = hashlib.sha256(t.encode()).hexdigest()
            texts.setdefault(h, (t, []))[1].append(f"{label} ({f.name})")

    sep = "=" * 78
    parts = [
        "Licenças de terceiros dos binários do rose-fsr",
        "",
        "Os executáveis rose-fsr, rose-fsr-gui e layer/librose_fsr_layer.so embutem",
        "o código dos crates Rust abaixo (e a GUI, as fontes padrão do egui). Esta",
        "lista e os textos de licença que vêm com cada um acompanham o binário,",
        "como essas licenças pedem. O código do próprio rose-fsr está em LICENSE;",
        "a arte e as fontes da interface, em THIRD-PARTY-NOTICES.md.",
        "",
        sep, "Crates", sep, *index,
    ]
    if missing:
        parts += ["", "Sem arquivo de licença no pacote publicado (valem a licença declarada",
                  "e os textos padrão dela, que aparecem abaixo para outros crates):",
                  *("  " + m for m in missing)]
    for t, users in texts.values():
        parts += ["", sep, "Usado por:", *("  " + u for u in users), sep, "", t]
    out_path.write_text("\n".join(parts) + "\n", encoding="utf-8")
    print(f"{out_path}: {len(crates)} crates, {len(texts)} textos distintos, "
          f"{len(missing)} sem arquivo de licença")
    for m in missing:
        print("  sem arquivo:", m)
    return 0


if __name__ == "__main__":
    sys.exit(main())
