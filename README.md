# rose-fsr

Geração de quadros para o cliente Linux do ROSE Online sem alterar nenhum
arquivo do jogo. Um wrapper (`rose-fsr`) é chamado pelo `rose-updater` no
lugar do `trose`, liga a camada Vulkan `VK_LAYER_ROSE_fsr` e faz `exec` do
jogo original.

## Como funciona

O app gera quadros extras entre os quadros que o jogo desenha, sem mudar
nenhum arquivo do ROSE. Apesar do nome, não usa o FSR da AMD. O FSR precisa
saber como cada pixel se move entre um quadro e outro, e o ROSE não fornece
isso. Por isso o movimento é calculado por uma interpolação própria, feita na
placa de vídeo.

### As três peças (pasta `dist/`)

| Peça | O que é |
|---|---|
| `rose-fsr-gui` | A janela de configuração, que abre o jogo |
| `rose-fsr` | Um programa intermediário que o updater executa no lugar do jogo |
| `layer/` | A camada Vulkan (`librose_fsr_layer.so` + manifesto `.json`), que faz a geração de quadros |

### 1. Como o jogo é aberto

1. Em "Jogar", a GUI roda `rose-updater --exe dist/rose-fsr` na pasta do
   jogo. Passa junto o multiplicador (`ROSE_FSR_MULT=2|3`) e a sincronização
   vertical (`ROSE_FSR_PRESENT_MODE=fifo`).
2. O updater faz o trabalho normal dele (login, verificação, argumentos do
   servidor). Na hora de abrir o jogo, executa o `rose-fsr` no lugar do
   `trose`.
3. O `rose-fsr`:
   - define `VK_ADD_LAYER_PATH` (onde fica a camada) e
     `VK_INSTANCE_LAYERS=VK_LAYER_ROSE_fsr`;
   - substitui a si mesmo pelo `./trose` original (`exec`: mesmo processo,
     mesmos argumentos).
4. O carregador do Vulkan lê essas variáveis e coloca a camada entre o jogo
   e o driver. Todo pedido do jogo à placa de vídeo passa por ela.

Nada é gravado na pasta do jogo. A camada existe só na memória daquele
processo.

### 2. O que a camada faz com a imagem

**Imagens trocadas.** Quando o jogo pede as imagens da tela ao Vulkan, a
camada entrega imagens dela própria. O jogo desenha nelas achando que são a
tela.

**Uma linha de execução própria para a tela.** Quando o jogo entrega um
quadro pronto, a camada repassa esse quadro para uma linha de execução dela
(`rose-fsr-present`), que usa uma fila separada da GPU. Essa linha:
- mostra o quadro real e mais 1 (no 2x) ou 2 (no 3x) quadros gerados,
  igualmente espaçados;
- com a sincronização vertical ligada, segura o jogo em
  `refresh ÷ multiplicador` (165 Hz: 82 fps no 2x, 55 no 3x).

Por isso o limite de FPS do jogo deve ser esse valor, que é o que a GUI
mostra.

**Captura de partes do quadro.** A camada observa os comandos que o jogo
manda à placa, sem alterar nenhum deles, e copia para si:
- a **cena 3D sem a interface**;
- uma **cópia da cena antes dos nomes, partículas e brilhos**;
- a **profundidade** da cena.

#### A cada quadro real (~5 ms de GPU, na fila separada)

- **Estimativa de movimento**, de imagens reduzidas até a resolução cheia:
  - para cada ponto do quadro intermediário, procura o deslocamento em que o
    quadro anterior e o atual combinam;
  - um movimento geral da imagem ajuda nos giros rápidos de câmera.
- **Câmera reconstruída:** com a profundidade, calcula o giro e o
  deslocamento da câmera entre os dois quadros. Assim o cenário parado se
  move de forma exata, e também é marcado o que se move sozinho
  (personagens, montarias, efeitos).
- **Detecção de texto e brilho:**
  - acha os nomes sobre as cabeças;
  - trata o brilho (glow) como uma camada à parte, para o halo do cabelo não
    se descolar nos giros.

#### A cada quadro gerado (~1,2 ms)

- Cada pixel é montado a partir dos dois quadros reais. A fonte é a câmera
  (cenário) ou o fluxo de movimento (o que se move sozinho), e a
  profundidade decide quem fica na frente.
- A interface (HUD, janelas) e os textos são copiados do quadro real, então
  ficam nítidos.
- Onde os dois quadros discordam demais, usa o quadro real mais próximo em
  vez de inventar.

(Tempos medidos numa RX 9060 XT em 1440p.)

### 3. A GUI

- **Configuração:**
  - pasta do jogo (com seletor de pasta);
  - 2x ou 3x;
  - monitor, com o refresh lido do `xrandr` ou digitado à mão.
- **Avisos:** mostra o limite de FPS que o jogo deve ter e avisa quando ele
  fica abaixo de ~50 fps reais, onde os artefatos aumentam.
- **Configurações salvas:** ficam em `rose-fsr-gui.conf`, ao lado do
  executável, então a pasta `dist/` funciona em qualquer lugar.
- **Idiomas:** 10, escolhidos no seletor. Os alfabetos cirílico, japonês e
  chinês vêm de fontes embutidas.
- **Ícone no Wayland:** o mascote é enviado ao compositor pelo protocolo
  `xdg-toplevel-icon`.

### Limites

- **Quadros gerados no 3x:** o movimento entre quadros reais é 1,5x maior e
  2 de cada 3 quadros são gerados, então os erros aparecem mais. Coisas que
  mudam de forma rápido, como asas batendo e cabelo ao virar, são as mais
  difíceis.
- **Atraso:** a interpolação adiciona cerca de um quadro real de atraso,
  porque precisa do quadro seguinte para gerar o do meio.
- **Anti-cheat:** no build analisado, o anti-cheat do cliente Linux é vazio e
  não verifica nada. Os relatórios de travamento listam a camada entre os
  módulos carregados. Isso pode mudar com updates do jogo (veja
  [Anti-cheat](#anti-cheat)).

Os detalhes técnicos (variáveis de ambiente, testes offline, medições de
qualidade) estão nas seções abaixo.

## Estado

| Fase | O quê | Estado |
|---|---|---|
| 1 | Wrapper + camada passthrough com log | feito |
| 2 | Proxy swapchain (jogo renderiza em imagens da camada, cópia no present) | feito |
| 3 | Thread de present própria com fila própria (compute assíncrona) + multiplicador de quadros (duplicação, teste de pacing) | feito |
| 4 | Framegen modo A: fluxo óptico próprio (compute) + interpolação | feito (ajuste fino com imagens do jogo) |
| 5 | Framegen modo B: quadro sem HUD + profundidade capturados do jogo (o jogo não gera motion vectors, então o FSR 3.1 não se aplica direto) | em andamento: cena sem HUD, nomes e profundidade capturados; ajuste com dados do jogo |

## Build

```sh
./build.sh          # gera dist/rose-fsr, dist/rose-fsr-gui, dist/rose-fsr-gui.desktop, dist/rose-fsr.png e dist/layer/
```

## Interface

`dist/rose-fsr-gui` (ou o atalho `dist/rose-fsr-gui.desktop`, com ícone, que pode ser
copiado para `~/.local/share/applications/`): pasta do jogo (digitada ou
pelo "Procurar…", o seletor de pastas do sistema via xdg-desktop-portal), geração de
quadros 2x ou 3x e o monitor (refresh detectado pelo `xrandr`, ou manual).
Mostra o fps que o jogo deve ter, refresh ÷ multiplicador (165 Hz: 82 fps em
2x, 55 em 3x): o limite de FPS do jogo tem que ser esse. Abaixo, os quadros
saem irregulares; acima, o jogo só espera a tela. Avisa quando fica abaixo
de ~50 fps reais (mais artefatos). "Jogar" roda
`rose-updater --exe dist/rose-fsr` na pasta do jogo com `ROSE_FSR_MULT` e
`ROSE_FSR_PRESENT_MODE=fifo` (e `ROSE_FSR_DUMP=every:10` se marcado em
Avançado).

Portátil: a pasta `dist/` funciona em qualquer lugar (a GUI acha o
`rose-fsr` ao lado dela, o wrapper acha `layer/` ao lado dele, e o manifesto
aponta a biblioteca com caminho relativo). As escolhas ficam em
`rose-fsr-gui.conf`, ao lado do executável. Na primeira vez, se só existir a
configuração das versões anteriores (`~/.config/rose-fsr/gui.conf`), ela é
copiada para lá; se a pasta do app não aceitar escrita, a GUI segue usando a
de `~/.config`. Logs e dumps continuam em `~/.cache/rose-fsr/`. O atalho
`rose-fsr-gui.desktop` tem o caminho absoluto de onde o `build.sh` rodou: ao
mover a pasta, ajuste o `Exec=`/`Icon=` dele.

Ícone da janela: no X11 vem embutido no executável; no Wayland, onde a janela
não tem ícone próprio, a GUI envia o mascote pelo protocolo
`xdg-toplevel-icon-v1` (KWin 6.1+, Mutter 47+), na mesma conexão do winit
(`crates/gui/src/wl_icon.rs`). Assim a barra de título e a de tarefas mostram
o mascote sem instalar o `.desktop`. Num compositor sem o protocolo, aparece o
ícone genérico, a menos que o atalho esteja em `~/.local/share/applications/`.

O visual segue o do [rose_calc](https://github.com/luizopiloto/rose_calc) (fundo violeta, painel de pergaminho com borda
dourada, o rosa e o dourado do ROSE), com o mesmo mascote no cabeçalho
(`crates/gui/assets/mascot.png`, arte original do autor, fora da licença MIT;
veja [Licença](#licença))
e as fontes Fredoka (títulos, instâncias fixas 500/600 da fonte variável) e
Barlow (texto), convertidas para TTF e embutidas no executável; licença SIL
OFL 1.1 em `crates/gui/assets/fonts/OFL.txt`.

Idiomas: português (Brasil e Portugal), inglês (EUA e Reino Unido), espanhol,
italiano, japonês, tagalo, russo e chinês simplificado, escolhidos no canto
superior direito. O primeiro vem do locale do sistema (`LANG`; inglês dos EUA
se não houver um desses) e a escolha fica no `rose-fsr-gui.conf`. Os textos estão em
`crates/gui/src/i18n.rs` (marcadores como `{hz}`; um teste confere que toda
tradução tem os mesmos da original). Barlow e Fredoka só têm o alfabeto
latino: cirílico, japonês e chinês vêm de subconjuntos da Noto Sans e da Noto
Sans CJK (faces JP e SC, porque vários ideogramas mudam de forma entre os
dois idiomas) só com os caracteres das traduções, ~360 KB no total. Depois de
mudar um texto nesses idiomas, gere de novo com
`python3 crates/gui/tools/subset_fonts.py` (precisa do `fonttools`).

## Uso

```sh
/caminho/rose-linux/rose-updater --exe /caminho/rose_fsr/dist/rose-fsr
```

O updater roda o executável com o cwd na pasta do jogo e repassa
`--init --server connect.roseonlinegame.com`; o wrapper procura `./trose`.
Deixe o `dist/` **fora** da pasta do jogo (o `--verify` do updater pode
mexer em arquivos desconhecidos lá).

Variáveis:

| Variável | Efeito |
|---|---|
| `ROSE_FSR_DISABLE=1` | wrapper executa o jogo sem a camada |
| `ROSE_FSR_PASSTHROUGH=1` | camada carregada, mas sem proxy swapchain |
| `ROSE_FSR_SYNC=1` | modo da fase 2 (cópia síncrona na fila do jogo, sem thread) |
| `ROSE_FSR_MULT=1..4` | quadros na tela por quadro do jogo (os extras são interpolados). O jogo fica limitado a tela/MULT fps: com 165 Hz, x2 = 82 fps de base (recomendado); x4 = 41 fps, mais artefatos (o log avisa abaixo de ~50 fps) |
| `ROSE_FSR_FG=0` | não interpola: os quadros extras são cópias (teste de pacing) |
| `ROSE_FSR_DEBUG=1\|2\|3` | 1: azul = pixel parado, vermelho = fallback para o quadro real; 2: fluxo |
| `ROSE_FSR_DUMP=N` | na N-ésima interpolação salva anterior/gerado/atual em `~/.cache/rose-fsr/dump-*.ppm` |
| `ROSE_FSR_CAMERA=0` | desliga a câmera reconstruída (cenário estático pelo movimento da câmera) |
| `ROSE_FSR_CAMPRED=0` | tira a câmera prevista da busca do fluxo (comparação) |
| `ROSE_FSR_CAM_FLOWAGREE=0` | desliga o teste que separa quem acompanha a câmera (comparação) |
| `ROSE_FSR_GLOW_SPLIT=0` | desliga a camada de brilho separada (halo do cabelo nos giros; comparação) |
| `ROSE_FSR_DEPTH=0\|std` | `0` desliga o uso da profundidade da cena; o padrão é a invertida do ROSE (1 perto, 0 no céu), `std` para a convencional |
| `ROSE_FSR_HUDLESS=0\|tarde` | padrão `cedo`: também captura a cena no 1º resolve (sem nomes/partículas/glow) para o movimento e a máscara de texto; `tarde` só a cena final; `0` desliga o modo B |
| `ROSE_FSR_TRACE=N\|arquivo` | registra no log a estrutura do quadro N (render passes, anexos, draws, shaders); com `arquivo`, a cada `touch ~/.cache/rose-fsr/trace-agora`; com `every:S`, a cada S segundos |
| `ROSE_FSR_DUMP=every:S` | a cada S segundos, em `~/.cache/rose-fsr/dumps/` (guarda os 8 últimos trios) |
| `ROSE_FSR_PRESENT_MODE=fifo\|mailbox\|immediate` | modo de present do swapchain real (padrão: o que o jogo pede) |
| `ROSE_FSR_PROXIES=2..8` | imagens proxy (padrão: as do swapchain real) |
| `ROSE_FSR_GAME=…` | caminho do executável do jogo |
| `ROSE_FSR_LAYER_DIR=…` | pasta do manifesto da camada |
| `ROSE_FSR_LOG=…` | arquivo de log da camada |

Logs: `~/.cache/rose-fsr/launcher.log` e `~/.cache/rose-fsr/layer.log`.

## Arquitetura (modo threaded)

O jogo adquire imagens proxy de um pool; no present dele, um submit na fila
do jogo transforma os semáforos do jogo em `ready[p]` e o índice vai para a
thread `rose-fsr-present`. Essa thread usa uma fila própria (família compute,
pedida a mais no `vkCreateDevice`), adquire o swapchain real, copia e
apresenta `MULT` vezes, espaçadas pelo intervalo médio do jogo. O pool de
proxies faz o papel de backpressure: com FIFO, o jogo fica limitado a
`refresh / MULT`.

## Interpolação (modo A)

Por quadro do jogo, na fila própria: cópia do proxy para um histórico,
pirâmide de luminância (1/2 a 1/16) e estimativa de movimento **simétrica**
do grosso para o fino: para cada pixel do quadro intermediário procura `d`
com `anterior(x+d) ≈ atual(x−d)`, o que dá o fluxo já no instante do quadro
gerado (sem buracos). O custo é SAD do patch **normalizado pelo contraste
local** (cenas escuras/suaves pesam igual às claras) + suavidade + viés para
zero + penalidade quando as duas pontas do vetor estão em áreas paradas (evita
casamentos falsos em áreas lisas). O fluxo final tem precisão de 1/4 de pixel
na meia resolução.

Por quadro gerado, em resolução cheia: cada pixel testa o vetor do seu bloco,
os dos blocos vizinhos e o zero, e fica com o que melhor casa as cores (borda
nítida em cabelo, grama, contornos); amostra `anterior(x+2t·d)` e
`atual(x−2(1−t)·d)` e mistura. Pixels idênticos nos dois quadros (HUD/UI
parada) são copiados; onde as duas amostras discordam, usa o quadro real mais
próximo.

Custo medido (RX 9060 XT, 1440p, quadros do jogo): ~2,5 ms de GPU por quadro
do jogo + 0,3–0,9 ms por quadro gerado, em fila compute assíncrona.

Limitação conhecida: detalhes finos que andam diferente do fundo atrás deles
(texto dos nomes sobre as cabeças, fios) podem sair quebrados no quadro
gerado — o vetor do fundo também "casa" ali. Resolver isso de verdade exige
o quadro sem HUD / profundidade do jogo (fase 5).

## Modo B: cena sem HUD

O trace do ROSE mostrou o pipeline (bgfx): sombra → cena MSAA 8x (cor +
D32) → resolve → glow → partículas → resolve para uma imagem 1x → último
render pass no backbuffer: 1 draw de tela cheia copia a cena e ~230 draws
desenham a interface (RmlUi/ImGui/sprites, sem teste de profundidade).

A camada observa (sem alterar) render passes, resolves/cópias e barreiras e,
em cada submit, escolhe como cena "a última imagem 1x do tamanho da tela
escrita antes do primeiro render pass no proxy" (e a profundidade da cena),
rastreando o layout delas. No `vkQueuePresentKHR` do jogo, ainda na fila
dele, copia a cena para uma imagem própria. A estimativa de movimento roda só
sobre a cena; no quadro gerado, os pixels onde o quadro final difere da cena
(interface) vêm do quadro real atual. Nomes e HUD ficam nítidos (andam a 60
Hz, sem interpolação). O log mostra `hudless: cena = ...` e quantos quadros
tiveram a cena capturada; sem cena detectada, volta ao modo A.

Primeiro teste no jogo: a cena foi detectada em 100% dos quadros e a HUD no
quadro gerado é idêntica à do quadro real. Mas os nomes de NPCs/jogadores são
desenhados dentro do passe 3D (sprites com teste de profundidade), então estão
na cena e continuam sendo interpolados.

Modo `cedo` (padrão): logo após o primeiro resolve da cena (antes de partículas, glow
e nomes) a camada grava, no command buffer do jogo e fora de render pass, uma
cópia da cena; a saída do jogo não muda. Usar essa cena diretamente deixava
tochas, portal e halos (15–20% da tela) a 60 Hz, com emendas. Por isso ela só
serve para:

- a estimativa de movimento (sem letras nem brilhos atrapalhando);
- a máscara de texto (`text.comp`): glow, fogo e partículas só clareiam a cena
  (completa − cedo ≥ 0), enquanto o texto dos nomes tem contorno escuro e
  preenchimento claro (diferenças negativas e positivas lado a lado numa
  janela 5x5).

A imagem interpolada continua sendo a cena completa; só os pixels de texto
(no quadro atual ou no anterior) vêm do quadro real, e amostras que caem em
texto do outro quadro são trocadas. Os dumps ganham `4-early-prev` e
`5-early-cur`, e o replay usa os seis arquivos quando existem.

Em boa parte dos quadros (~70% num teste longo) o ROSE não faz o segundo
passe MSAA com resolve na cena principal: compõe nomes, partículas e brilho
num passe 1x noutra imagem (com profundidade 1x própria, vazia), que é a
que o quadro final lê. Por isso a cena final é a última imagem de tela
cheia escrita antes do passe do proxy, enquanto a cena principal (alvo do
primeiro resolve, da cópia cedo) e a profundidade vêm do passe MSAA. O log
registra cada variação da estrutura dos quadros (`estrutura #N`).

### Movimento global (giros rápidos da câmera)

Girando a câmera rápido o fundo anda >100 px por quadro, e a busca
grosso→fino perdia o fundo (blocos, "parado" no teto e em paredes escuras).
Agora `gsad.comp` mede o custo de cada deslocamento inteiro no nível mais
grosso sobre a imagem inteira (±12 px em 1/16 = até 384 px por quadro) e
`gpick.comp` escolhe o melhor, com refinamento sub-pixel. Esse vetor entra
como candidato em todos os níveis da estimativa (sem pagar suavidade, para
escapar de uma predição errada) e na escolha por pixel do quadro gerado.
A atração para "parado" do nível grosso foi mantida: sem ela, NPCs quase
parados na tela pegavam o vetor do fundo. A penalidade de movimento passou a
ser limitada (desempate em áreas lisas, sem crescer com o tamanho do giro).

Objetos perto da câmera (outro jogador ao lado) andam muito mais que o fundo,
e no sentido oposto, quando ela gira em volta do personagem: no dump de teste,
+160 px contra −40 px do fundo. Por isso a pirâmide ganhou um 5º nível (1/32,
raio 4): a busca local alcança ~±170 px de vetor simétrico. O vetor global
continua medido em 1/16 (em 1/32 um giro moderado vira menos de 1 px e o
vetor se perde). Limite conhecido: estruturas finas (hastes, estandartes) com
movimento grande e oposto ao fundo ainda se partem: a cada quadro aparece
fundo que nenhum dos dois quadros mostra; resolver isso pede a profundidade.

### Profundidade (oclusão)

No present, na fila do jogo, `depth.comp` lê a profundidade da cena (amostra
0 do D32 MSAA 8x, por uma view nossa da imagem do jogo, que volta ao layout
de antes) para uma imagem R32F por proxy. Com ela:

- `tiles.comp`: por bloco de 16x16 px, o vetor da superfície mais próxima e o
  da mais distante entre os vetores "de verdade" (pontas na mesma
  profundidade e cores casando), um grupo de GPU por bloco com redução em
  memória compartilhada;
- no quadro gerado, um vetor de frente cujas duas pontas caem na
  profundidade do objeto ganha do fundo (o fundo está atrás dele, mesmo que
  também case as cores);
- onde as amostras discordam, o vetor de fundo da vizinhança é testado e
  só as pontas que caem no fundo são usadas (o fundo que aparece de trás de
  um objeto vem do quadro em que ele está visível, em vez de pedaços do
  objeto).

Numa cena sintética (fundo −40 px, haste e estandarte perto da câmera +160
px), os erros no fundo perto do objeto caíram de 16% para 3% dos pixels. Em
7 pares reais do ROSE (gabarito = quadro do meio, cenas cedo): 25,45 → 25,71
dB, pixels errados onde há movimento 6,1% → 5,8%.
Debug: `ROSE_FSR_DEBUG=1` pinta frente escolhida (amarelo), fundo usado
(laranja) e lado oculto (ciano); `ROSE_FSR_DEBUG=3` mostra a profundidade.
Os dumps ganham `6-depth-prev.pfm` e `7-depth-cur.pfm`.

Cada dump salva também o quadro real seguinte (`8-next.ppm`,
`9-early-next.ppm`, `10-depth-next.pfm`). Com `ROSE_FSR_REPLAY_NEXT=1` o
replay interpola do anterior para o seguinte, e o `2-cur` do dump serve de
gabarito para o quadro do meio (medida objetiva com cenas reais; o
movimento é o dobro do real).

### Câmera reconstruída

O ROSE não entrega o movimento de cada pixel, mas com a profundidade dá para
reconstruir o da câmera (`cam.rs`). Por quadro real, um Gauss-Newton robusto
na GPU (`camacc`/`camsolve`, 12 iterações, sem leitura de volta) acha a
rotação e a translação que levam os pontos do quadro anterior aos do atual,
usando os vetores do fluxo como correspondências; o foco vem de 45° de campo
vertical (medido nos dumps; `ROSE_FSR_FOVY` muda). Se menos de 30% dos
pontos concordam (outra câmera, fluxo quebrado), o quadro fica só com o
fluxo. `camstatic` marca o que se move sozinho (personagem andando, efeito).

Por quadro gerado, `camsplat` projeta os pixels estáticos dos dois quadros
reais para o instante t com teste de profundidade, e `interp.comp` volta de
cada pixel ao quadro real (posição exata, cor bilinear): a superfície mais
perto vence, o fundo que aparece vem do quadro em que está visível, e onde
as duas pontas são a mesma superfície mas as cores discordam a câmera é
descartada ali. Onde o fluxo liga dois pontos que se moveram sozinhos, vale
o fluxo.

Nos 15 pares reais (gabarito = quadro do meio): 30,62 → 32,88 dB; nos pares
com a câmera girando/andando, +4 a +9 dB. Custo: +~1,1 ms de análise; a
geração fica mais barata (pula a busca do fluxo onde a câmera vale).
`ROSE_FSR_CAMERA=0` desliga; `ROSE_FSR_DEBUG=1` pinta de violeta os pixels
vindos da câmera.

**Quem acompanha a câmera.** Com o personagem correndo e a câmera atrás,
levado pela câmera um pixel do corpo cai em outra parte do mesmo corpo
(mesma profundidade, cor parecida) ou atrás dela, e passava por cenário
parado: a montaria era projetada no lugar errado (ghosting de lado). Agora
`camstatic` também reprova o pixel quando o vetor do fluxo explica a cor
(bloco 3x3) bem melhor que a câmera, e `interp.comp` usa o fluxo quando
qualquer ponta do vetor está numa vizinhança (±3 px) com 2 de 5 amostras em
movimento, o que cobre os furos da máscara nas partes de cor uniforme.
Exigir só que o fluxo concorde com a câmera jogava a câmera fora onde o
fluxo erra (−0,7 a −2 dB); assim ficou 33,40 → 33,65 dB nos 24 pares.
`ROSE_FSR_CAM_FLOWAGREE=0` desliga o teste (comparação).

**Brilho do cabelo nos giros.** O brilho (glow) do jogo é pintado depois da
cena, por cima dos pixels de fundo em volta do cabelo: esses pixels têm a
profundidade e o movimento do fundo, então nos giros rápidos o halo andava
com o fundo e descolava do personagem, deixando pontos de grama/escuro na
borda. Agora a geração usa a cena cedo como base e trata a diferença para a
cena completa como uma camada (com sinal: o brilho clareia, as placas das
lojas e a fumaça escurecem). Por pixel:
- se a camada casa ao longo do caminho da base (câmera ou fluxo), ela está
  sobre o próprio objeto e vai junto, alinhada (igual a antes);
- senão (halo parado sobre fundo que anda) ela anda à parte: parada se está
  no mesmo lugar nos dois quadros; senão pelo vetor que melhor a casa entre o
  do pixel, zero e o do objeto mais perto da vizinhança, com desempate pelo
  menor movimento (num brilho uniforme um vetor grande leva as duas pontas
  para fora dele, onde "nada" casa com "nada");
- sem brilho em x nos dois quadros reais, não há brilho no meio.
Na borda, onde só uma ponta do fluxo cai em algo que se move, o fluxo só
ganha da câmera se casar as cores claramente melhor (metade do erro): num chão
de textura em faixas um vetor errado casa quase tão bem, e o chão ao lado da
asa da montaria borrava. A câmera também cede quando o objeto mais perto da
vizinhança passa na frente naquele instante: pelo vetor dele, a mesma
superfície nos dois quadros, mais perto do que aquilo para onde o vetor do
fundo aponta (sem exigir a profundidade do ponto mais perto do bloco, que
numa montaria grande e perto da câmera varia muito da cabeça à ponta da asa). No cabelo do giro de
teste (5°/quadro): 234 → 36 pixels ruins; gabarito (32 pares): sem perda.
`ROSE_FSR_GLOW_SPLIT=0` desliga a camada (comparação); no `ROSE_FSR_DEBUG=1`,
laranja = câmera válida recusada por movimento.

**x3 (e acima).** Os vetores do fluxo são estimados para o instante do meio
(t = 1/2) e guardados na posição que cada objeto tem nesse instante. Num
quadro gerado em t = 1/3 ou 2/3, o vetor do pixel x é lido em
m = x − (1 − 2t)·d (duas iterações), não em x: ler em x errava 1/3 do
movimento nas bordas de quem se move (cabelo/mochila picotados ao virar o
personagem). Em x3 o jogo roda a ~55 fps num monitor de 165 Hz: o movimento
entre quadros reais é 1,5x maior e 2 de cada 3 quadros são gerados, então o
que o fluxo erra (bordas de algo que muda de forma, como um personagem
virando) aparece mais que em x2.
Asas batendo (montaria voando) andam 100+ px e mudam de forma entre dois
quadros reais: o fluxo dá a elas o vetor do fundo, as duas pontas caem no
chão e a asa sumia nos quadros gerados (pisca). Nos quadros fora do meio
(x3+), onde o quadro real mais próximo tem algo mais perto que o amostrado,
em movimento (máscara da câmera, voto 2 de 5) e não acompanhado pelo fluxo
(pelo vetor dele, o outro quadro mostra algo mais longe), mostra esse quadro
real como está: a asa anda aos saltos em vez de sumir. Em x2 não se aplica.

**Previsão (giros rápidos).** Girando a ~5–7° por quadro (100–200 px), a
busca do fluxo se perde e a câmera não passava no critério. Antes da busca,
`campred`/`camphoto` escolhem, pelo erro fotométrico no nível 1/16 (imagem
contra imagem pela profundidade, sem fluxo), entre câmera parada, a do
quadro anterior (num giro a velocidade quase não muda: 6,8° → 7,5° nos
dumps) e um giro tirado do movimento global. A anterior vira candidata nos
níveis grossos da busca (1/8 para cima) e todas viram ponto de partida do
ajuste. A estimativa anterior vale mesmo sem ter passado no critério: o
ajuste cai perto mesmo com fluxo ruim, e a escolha fotométrica a descarta
se estiver errada. O solver passou a amortecer pela diagonal (Marquardt):
pelo traço, a translação (escala ~0,05 da rotação) quase não andava, e a
câmera orbitando o personagem (giro + translação lateral) não convergia.
Nos dois giros rápidos dos dumps, com a câmera do quadro anterior: 1–5% →
59–72% de concordância, personagens e torres inteiros no quadro gerado. O
primeiro quadro de um giro (sem anterior) ainda pode falhar.
`ROSE_FSR_CAMPRED=0` tira o candidato da busca (para comparar). O log
mostra `câmera em V/N quadros (concordância X%, prevista: anterior A global
G parada P)`.

### Replay offline

Roda os shaders da camada sobre um trio salvo por `ROSE_FSR_DUMP`, sem jogo:

```sh
ROSE_FSR_REPLAY=~/.cache/rose-fsr/dumps/003 ROSE_FSR_REPLAY_OUT=/tmp/r003 \
  cargo test --release -p rose-fsr-layer replay -- --ignored --nocapture
```

Grava `/tmp/r003-{0-prev,1-gen,2-cur}.ppm` (com `-3-ui.ppm` presente, replay no modo B); aceita `ROSE_FSR_DEBUG=1|2` e
`ROSE_FSR_REPLAY_T` (instante, padrão 0.5). `ROSE_FSR_REPLAY_PRIME=<prefixo>` alimenta antes o `-4-early-prev` /
`-6-depth-prev` desse prefixo (o quadro anterior ao par, para a câmera
prevista); o replay imprime a câmera estimada. `ROSE_FSR_REPLAY_FLOW=1|pred`
grava o fluxo ou o campo previsto. `ROSE_FSR_REPLAY_STAT=1` grava as máscaras de
estático da câmera (R16F cru, na metade inicial do `.rg16f`).
`ROSE_FSR_REPLAY_PROF=1` imprime o tempo de GPU de cada passo da análise e da
geração (e da estimativa de movimento por nível), para achar gargalos.

## Teste sem o jogo

```sh
VK_ADD_LAYER_PATH=$PWD/dist/layer VK_INSTANCE_LAYERS=VK_LAYER_ROSE_fsr \
  vkcube --wsi wayland --c 300
cat ~/.cache/rose-fsr/layer.log
```

## Anti-cheat

Análise estática do `trose` (build de 11/dez/2026): a classe `AntiCheat` do
cliente Linux é um stub (thread que só dorme; as flags de detecção nunca são
ligadas). Isso pode mudar em qualquer update: reverifique após atualizações.
Relatórios de crash (sentry) listam os módulos carregados, incluindo a camada.

## Licença

MIT: veja [`LICENSE`](LICENSE). Duas coisas ficam de fora, detalhadas em
[`THIRD-PARTY-NOTICES.md`](THIRD-PARTY-NOTICES.md):

- **A arte.** O mascote e o ícone são desenhos originais a partir de um
  monstro do ROSE Online, fora da licença MIT. Use o código à vontade num
  fork, mas troque a arte.
- **As fontes embutidas.** Fredoka, Barlow, Noto Sans e Noto Sans CJK estão
  sob a SIL Open Font License 1.1, cujo texto fica ao lado delas em
  [`crates/gui/assets/fonts/OFL.txt`](crates/gui/assets/fonts/OFL.txt).

Ferramenta não oficial, feita por fã, sem afiliação com os responsáveis pelo
ROSE Online.
