#!/usr/bin/env python3
"""Gera os subconjuntos das fontes Noto usados pela interface.

Barlow e Fredoka só têm o alfabeto latino. Para russo (cirílico), japonês e
chinês simplificado, a interface embute só os caracteres que as traduções
usam (src/i18n.rs), recortados das fontes Noto do sistema (SIL OFL 1.1):

  assets/fonts/noto-sans-cyr-{400,700}.ttf   Noto Sans (cirílico)
  assets/fonts/noto-cjk-jp-{400,700}.otf     Noto Sans CJK JP (japonês)
  assets/fonts/noto-cjk-sc-{400,700}.otf     Noto Sans CJK SC (chinês simpl.)

Japonês e chinês usam faces diferentes porque vários ideogramas têm formas
próprias em cada idioma. Rode de novo depois de mudar um texto nesses
idiomas (precisa do fontTools: pip install fonttools):

  python3 crates/gui/tools/subset_fonts.py
"""

import pathlib
import sys

from fontTools import subset
from fontTools.ttLib import TTCollection, TTFont

GUI = pathlib.Path(__file__).resolve().parent.parent
OUT = GUI / "assets" / "fonts"
NOTO = pathlib.Path("/usr/share/fonts/noto")
NOTO_CJK = pathlib.Path("/usr/share/fonts/noto-cjk")
# Faces (por nome) dentro de NotoSansCJK-*.ttc.
CJK_FACES = {"jp": "Noto Sans CJK JP", "sc": "Noto Sans CJK SC"}


def needed_chars() -> str:
    text = (GUI / "src" / "i18n.rs").read_text(encoding="utf-8")
    # O latino (até U+036F) e a pontuação geral (U+2000-206F) já estão no
    # Barlow/Fredoka.
    return "".join(
        sorted({c for c in text if ord(c) >= 0x370 and not 0x2000 <= ord(c) <= 0x206F})
    )


def is_cyrillic(c: str) -> bool:
    return 0x0400 <= ord(c) <= 0x052F


def subset_font(font: TTFont, chars: str, out: pathlib.Path) -> None:
    opts = subset.Options()
    opts.hinting = False
    opts.desubroutinize = True
    opts.name_IDs = ["*"]
    opts.notdef_outline = True
    sub = subset.Subsetter(opts)
    sub.populate(text=chars)
    sub.subset(font)
    font.save(out)
    print(f"{out.relative_to(GUI)}: {out.stat().st_size // 1024} KiB")


def main() -> int:
    chars = needed_chars()
    cyr = "".join(c for c in chars if is_cyrillic(c))
    cjk = "".join(c for c in chars if not is_cyrillic(c))
    print(f"{len(cyr)} caracteres cirílicos, {len(cjk)} CJK/outros")
    OUT.mkdir(parents=True, exist_ok=True)
    for weight, name in [("400", "Regular"), ("700", "Bold")]:
        subset_font(TTFont(NOTO / f"NotoSans-{name}.ttf"), cyr, OUT / f"noto-sans-cyr-{weight}.ttf")
        coll = TTCollection(NOTO_CJK / f"NotoSansCJK-{name}.ttc")
        for tag, family in CJK_FACES.items():
            face = next(f for f in coll.fonts if f["name"].getDebugName(1) == family)
            subset_font(face, cjk, OUT / f"noto-cjk-{tag}-{weight}.otf")
    return 0


if __name__ == "__main__":
    sys.exit(main())
