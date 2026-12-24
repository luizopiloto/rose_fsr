# rose-fsr

Geração de quadros (frame generation) para o cliente Linux do ROSE Online, sem
alterar nenhum arquivo do jogo. Entre cada dois quadros que o jogo desenha, uma
camada Vulkan cria 1 (2x) ou 2 (3x) quadros intermediários: com o jogo a 82
fps, a tela recebe 165 quadros por segundo.

## Como funciona

O app gera quadros extras entre os quadros que o jogo desenha, sem mudar
nenhum arquivo do ROSE. Apesar do nome, não usa o FSR da AMD. O FSR precisa
saber como cada pixel se move entre um quadro e outro, e o ROSE não fornece
isso. Por isso o movimento é calculado por uma interpolação própria, feita na
placa de vídeo.

### As três peças (na pasta do pacote)

| Peça | O que é |
|---|---|
| `rose-fsr-gui` | A janela de configuração, que abre o jogo |
| `rose-fsr` | Um programa intermediário que o updater executa no lugar do jogo |
| `layer/` | A camada Vulkan (`librose_fsr_layer.so` + manifesto `.json`), que faz a geração de quadros |

### 1. Como o jogo é aberto

1. Em "Jogar", a GUI roda `rose-updater --exe <pasta do pacote>/rose-fsr` na pasta do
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

Esse limite é automático: quando todas as imagens da camada estão esperando
a tela, o jogo fica parado até uma ser liberada. O limite de FPS do próprio
jogo pode ficar desligado ou acima de `refresh ÷ multiplicador`; abaixo
disso, a tela fica sem quadro novo de vez em quando e o movimento sai
irregular.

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
- **Avisos:** mostra a que fps o jogo vai rodar e avisa quando fica abaixo
  de ~50 fps reais, onde os artefatos aumentam.
- **Configurações salvas:** ficam em `rose-fsr-gui.conf`, ao lado do
  executável, então a pasta do app funciona em qualquer lugar.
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
  [docs/TECNICO.md](docs/TECNICO.md#anti-cheat)).

## Requisitos

- **Linux x86_64** com glibc 2.34 ou mais nova (Ubuntu 22.04, Debian 12,
  Fedora 35 ou mais novos; Arch, CachyOS e derivados atuais).
- **O cliente Linux nativo do ROSE Online** (`rose-updater` e `trose` na
  mesma pasta). A versão Windows rodando pelo Wine/Proton não é suportada.
- **GPU com driver Vulkan** que tenha uma fila de computação livre além da
  que o jogo usa (praticamente toda GPU AMD, NVIDIA e Intel recente). Testado
  só numa AMD RX 9060 XT com o driver RADV (Mesa); NVIDIA e Intel não foram
  testadas.
- **Folga na GPU:** em 1440p, numa RX 9060 XT, ~5 ms por quadro real do jogo
  e ~1,2 ms por quadro gerado, numa fila separada.
- **Monitor de refresh alto.** O jogo roda a `refresh ÷ multiplicador`, e
  abaixo de ~50 fps reais os artefatos aumentam: 2x pede 100 Hz ou mais, 3x
  pede 150 Hz ou mais. A sincronização vertical (FIFO) fica ligada; o VRR
  (FreeSync/G-Sync) não é usado.
- **Para a interface:** Wayland ou X11. Opcionais:
  - `xrandr`, para detectar o refresh dos monitores (senão, digite o valor);
  - `xdg-desktop-portal`, para o botão "Procurar…" (senão, digite o caminho
    da pasta).

## Uso

1. Baixe o `rose-fsr-<versão>-linux-x86_64.tar.gz` em
   [Releases](https://github.com/luizopiloto/rose_fsr/releases) e extraia em
   qualquer pasta **fora** da pasta do jogo (a verificação de arquivos do
   updater pode mexer em arquivos desconhecidos lá):

   ```sh
   tar xzf rose-fsr-0.1.2-linux-x86_64.tar.gz
   cd rose-fsr-0.1.2-linux-x86_64
   ./rose-fsr-gui
   ```

2. Na janela, escolha:
   - a pasta do jogo (a que tem o `rose-updater`);
   - 2x ou 3x;
   - o monitor (o refresh é detectado; ou escolha "manual" e digite).
3. Clique em **Jogar**. O updater abre normalmente (login, atualização) e o
   jogo já começa com a geração de quadros.

A camada limita o jogo sozinha a `refresh ÷ multiplicador` (165 Hz: 82 fps
no 2x, 55 no 3x), o valor que a janela mostra. O **limite de FPS do jogo**
pode ficar desligado ou acima disso; só não o deixe abaixo, ou os quadros
saem irregulares.

As escolhas ficam em `rose-fsr-gui.conf`, ao lado do executável: a pasta pode
ir para qualquer lugar (inclusive um pendrive). Os logs ficam em
`~/.cache/rose-fsr/`. Para jogar sem a geração de quadros, abra o
`rose-updater` normalmente.

Sem a interface, pelo terminal (na pasta do jogo):

```sh
ROSE_FSR_MULT=2 ROSE_FSR_PRESENT_MODE=fifo ./rose-updater --exe /caminho/rose-fsr-0.1.2-linux-x86_64/rose-fsr
```

Diagnóstico e depuração (dumps de quadros, cores de debug, trace) ficam só no
terminal, por variáveis de ambiente: veja a tabela em
[docs/TECNICO.md](docs/TECNICO.md#uso). Elas também valem abrindo a
interface pelo terminal, que as repassa ao jogo.

A interface está em português (Brasil e Portugal), inglês (EUA e Reino
Unido), espanhol, italiano, japonês, tagalo, russo e chinês simplificado.

Compilar a partir do código, variáveis de ambiente e detalhes da
implementação: [docs/TECNICO.md](docs/TECNICO.md).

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
