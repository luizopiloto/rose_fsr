# Avisos de terceiros

O código do rose-fsr está sob a **licença MIT** (veja `LICENSE`). A interface
embute fontes com licença própria e uma arte original que a licença MIT não
cobre. Este arquivo é o aviso que precisa acompanhar qualquer cópia
distribuída (inclusive o executável `rose-fsr-gui`, que embute esses
arquivos).

| Componente | Licença | Uso |
|---|---|---|
| [Fredoka](https://github.com/hafontia/Fredoka) | SIL OFL 1.1 | títulos da interface |
| [Barlow](https://github.com/jpt/barlow) | SIL OFL 1.1 | texto da interface |
| [Noto Sans](https://github.com/notofonts/latin-greek-cyrillic) | SIL OFL 1.1 | texto em russo (subconjunto cirílico) |
| [Noto Sans CJK](https://github.com/notofonts/noto-cjk) JP e SC | SIL OFL 1.1 | texto em japonês e chinês (subconjuntos) |
| O mascote e o ícone | **fora da MIT** (veja abaixo) | identidade visual |

## Crates Rust embutidos nos binários

Os executáveis do release embutem o código dos crates de que dependem (egui,
winit, ash, …), quase todos sob MIT, Apache-2.0 ou similares, e a GUI embute
as fontes padrão do egui (Hack, Ubuntu Light, Noto Emoji). A lista completa
e os textos das licenças vão no pacote do release, em
`licenses/THIRD-PARTY-LICENSES.txt`, gerado por
`tools/third_party_licenses.py`.

## Fontes: SIL Open Font License 1.1

Em `crates/gui/assets/fonts/`, recortadas para os caracteres que a interface
usa (`crates/gui/tools/subset_fonts.py`). O texto completo da licença e os
avisos de copyright ficam ao lado das fontes, em
[`crates/gui/assets/fonts/OFL.txt`](crates/gui/assets/fonts/OFL.txt) (no
pacote do release, `licenses/OFL.txt`), como a OFL exige.

- Copyright 2016 The Fredoka Project Authors
- Copyright 2017 The Barlow Project Authors
- Copyright 2022 The Noto Project Authors
- Copyright 2014-2021 Adobe (Noto Sans CJK, derivada da Source Han Sans; nome
  reservado "Source")

Fredoka, Barlow e Noto Sans não declaram nome reservado. Os subconjuntos da
Noto Sans CJK mantêm o nome "Noto Sans CJK", que não usa o nome reservado.

## Arte: original e fora da licença MIT

`crates/gui/assets/mascot.png` e `crates/gui/assets/icon.png` (e o
`dist/rose-fsr.png` gerado a partir dele) são arte original de luizopiloto,
desenhada a partir de um monstro do ROSE Online, a mesma do projeto
[rose_calc](https://github.com/luizopiloto/rose_calc).
**Não** estão incluídas na licença MIT: peça permissão antes de reutilizá-las
e troque-as num fork.

O design do personagem original pertence aos detentores dos direitos do ROSE
Online.

## ROSE Online

Ferramenta não oficial, feita por fã. Não é afiliada, endossada nem
patrocinada pelos responsáveis pelo ROSE Online; o nome é usado só para dizer
para qual jogo o app serve. O rose-fsr não modifica nem redistribui nenhum
arquivo do jogo.
