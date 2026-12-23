//! Textos da interface em cada idioma.
//!
//! Marcadores entre chaves (`{hz}`, `{fps}`...) são trocados por [`fill`].
//! Os caracteres fora do alfabeto latino (cirílico, japonês, chinês) vêm de
//! subconjuntos das fontes Noto embutidos no executável: depois de mudar um
//! texto nesses idiomas, rode `crates/gui/tools/subset_fonts.py`.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lang {
    PtBr,
    PtPt,
    EnUs,
    EnGb,
    Es,
    It,
    Ja,
    Tl,
    Ru,
    ZhCn,
}

impl Lang {
    pub const ALL: [Lang; 10] = [
        Lang::PtBr,
        Lang::PtPt,
        Lang::EnUs,
        Lang::EnGb,
        Lang::Es,
        Lang::It,
        Lang::Ja,
        Lang::Tl,
        Lang::Ru,
        Lang::ZhCn,
    ];

    /// Código BCP 47 (gravado na configuração).
    pub fn code(self) -> &'static str {
        match self {
            Lang::PtBr => "pt-BR",
            Lang::PtPt => "pt-PT",
            Lang::EnUs => "en-US",
            Lang::EnGb => "en-GB",
            Lang::Es => "es",
            Lang::It => "it",
            Lang::Ja => "ja",
            Lang::Tl => "tl",
            Lang::Ru => "ru",
            Lang::ZhCn => "zh-CN",
        }
    }

    /// Nome do idioma nele mesmo (para o seletor).
    pub fn native_name(self) -> &'static str {
        match self {
            Lang::PtBr => "Português (Brasil)",
            Lang::PtPt => "Português (Portugal)",
            Lang::EnUs => "English (US)",
            Lang::EnGb => "English (UK)",
            Lang::Es => "Español",
            Lang::It => "Italiano",
            Lang::Ja => "日本語",
            Lang::Tl => "Tagalog",
            Lang::Ru => "Русский",
            Lang::ZhCn => "简体中文",
        }
    }

    pub fn from_code(code: &str) -> Option<Lang> {
        Lang::ALL
            .into_iter()
            .find(|l| l.code().eq_ignore_ascii_case(code))
    }

    /// Pelo locale do sistema (LC_ALL, LC_MESSAGES, LANG); inglês (EUA) se
    /// nenhum dos idiomas servir.
    pub fn from_env() -> Lang {
        ["LC_ALL", "LC_MESSAGES", "LANG"]
            .iter()
            .filter_map(|v| std::env::var(v).ok())
            .find(|v| !v.is_empty() && v != "C" && v != "POSIX")
            .map_or(Lang::EnUs, |v| Lang::from_locale(&v))
    }

    /// "pt_BR.UTF-8" -> PtBr, "en_GB" -> EnGb, "zh_CN" -> ZhCn...
    pub fn from_locale(locale: &str) -> Lang {
        let base = locale.split(['.', '@']).next().unwrap_or("");
        let mut it = base.split(['_', '-']);
        let lang = it.next().unwrap_or("").to_ascii_lowercase();
        let region = it.next().unwrap_or("").to_ascii_uppercase();
        match (lang.as_str(), region.as_str()) {
            ("pt", "PT") => Lang::PtPt,
            ("pt", _) => Lang::PtBr,
            ("en", "GB" | "UK" | "IE" | "AU" | "NZ") => Lang::EnGb,
            ("en", _) => Lang::EnUs,
            ("es", _) => Lang::Es,
            ("it", _) => Lang::It,
            ("ja", _) => Lang::Ja,
            ("tl" | "fil", _) => Lang::Tl,
            ("ru", _) => Lang::Ru,
            ("zh", _) => Lang::ZhCn,
            _ => Lang::EnUs,
        }
    }

    /// Número com o separador decimal do idioma.
    pub fn num(self, x: f32, decimals: usize) -> String {
        let s = format!("{x:.decimals$}");
        match self {
            Lang::PtBr | Lang::PtPt | Lang::Es | Lang::It | Lang::Ru => s.replace('.', ","),
            _ => s,
        }
    }

    pub fn tr(self) -> &'static Tr {
        match self {
            Lang::PtBr => &PT_BR,
            Lang::PtPt => &PT_PT,
            Lang::EnUs => &EN_US,
            Lang::EnGb => &EN_GB,
            Lang::Es => &ES,
            Lang::It => &IT,
            Lang::Ja => &JA,
            Lang::Tl => &TL,
            Lang::Ru => &RU,
            Lang::ZhCn => &ZH_CN,
        }
    }
}

/// Troca cada `{nome}` do texto pelo valor correspondente.
pub fn fill(template: &str, args: &[(&str, &str)]) -> String {
    let mut s = template.to_owned();
    for (k, v) in args {
        s = s.replace(&format!("{{{k}}}"), v);
    }
    s
}

pub struct Tr {
    pub language: &'static str,
    pub title: &'static str,
    pub tagline: &'static str,
    pub game_folder: &'static str,
    pub browse: &'static str,
    pub game_folder_note: &'static str,
    pub updater_found: &'static str,
    pub updater_missing: &'static str,
    pub picker_title: &'static str,
    pub frame_gen: &'static str,
    pub monitor: &'static str,
    pub manual: &'static str,
    pub primary: &'static str,
    pub hz: &'static str,
    pub no_monitors: &'static str,
    pub fps_cap: &'static str,
    /// {hz} {mult} {fps}
    pub fps_calc: &'static str,
    /// {hz} {gen}
    pub fps_explain: &'static str,
    pub gen_one: &'static str,
    pub gen_two: &'static str,
    /// {min} {alt}
    pub warn_try_2x: &'static str,
    /// {min}
    pub warn_low: &'static str,
    pub advanced: &'static str,
    pub dumps: &'static str,
    pub open_logs: &'static str,
    pub play: &'static str,
    pub playing: &'static str,
    pub save: &'static str,
    pub st_closed: &'static str,
    /// {code}
    pub st_exit: &'static str,
    pub st_signal: &'static str,
    /// {err}
    pub st_watch_err: &'static str,
    /// {path}
    pub st_no_updater: &'static str,
    /// {path}
    pub st_no_wrapper: &'static str,
    /// {mult} {pid}
    pub st_launched: &'static str,
    /// {path} {err}
    pub st_launch_err: &'static str,
    pub st_saved: &'static str,
}

const PT_BR: Tr = Tr {
    language: "Idioma",
    title: "Geração de quadros",
    tagline: "Mais quadros na tela, sem mexer em nenhum arquivo do jogo.",
    game_folder: "Pasta do jogo",
    browse: "Procurar…",
    game_folder_note: "A pasta onde está o rose-updater.",
    updater_found: "rose-updater encontrado",
    updater_missing: "rose-updater não encontrado nesta pasta",
    picker_title: "Pasta do jogo (com o rose-updater)",
    frame_gen: "Geração de quadros",
    monitor: "Monitor",
    manual: "manual",
    primary: "principal",
    hz: "Hz",
    no_monitors: "Não deu para detectar os monitores (xrandr); informe o refresh.",
    fps_cap: "Limite de FPS do jogo",
    fps_calc: "{hz} Hz ÷ {mult} = {fps} fps reais",
    fps_explain: "Ajuste o limite de FPS do jogo para esse valor. A tela mostra {hz} quadros \
                  por segundo, {gen} para cada quadro do jogo. Abaixo desse valor os quadros \
                  saem irregulares (tremidos); acima, o jogo só espera a tela. Trocou de \
                  multiplicador ou de monitor? Ajuste de novo. A sincronia vertical fica por \
                  conta da camada.",
    gen_one: "1 gerado",
    gen_two: "2 gerados",
    warn_try_2x: "Abaixo de ~{min} fps reais o movimento entre quadros é maior e os artefatos \
                  aumentam (cabelo e asas ao girar). Neste monitor o 2x dá {alt} fps.",
    warn_low: "Abaixo de ~{min} fps reais o movimento entre quadros é maior e os artefatos \
               aumentam. Neste monitor a geração de quadros fica limitada.",
    advanced: "Avançado",
    dumps: "Salvar dumps para diagnóstico (a cada 10 s, em ~/.cache/rose-fsr/dumps)",
    open_logs: "Abrir pasta dos logs",
    play: "Jogar",
    playing: "Em jogo",
    save: "Salvar",
    st_closed: "O jogo foi fechado.",
    st_exit: "O updater terminou com código {code}. Veja o log.",
    st_signal: "O updater foi encerrado por um sinal.",
    st_watch_err: "Erro ao acompanhar o jogo: {err}",
    st_no_updater: "{path} não tem o rose-updater.",
    st_no_wrapper: "rose-fsr não encontrado em {path}",
    st_launched: "Jogo aberto em {mult}x (pelo updater, pid {pid}).",
    st_launch_err: "Não foi possível abrir {path}: {err}",
    st_saved: "Configuração salva.",
};

const PT_PT: Tr = Tr {
    language: "Idioma",
    title: "Geração de fotogramas",
    tagline: "Mais fotogramas no ecrã, sem alterar nenhum ficheiro do jogo.",
    game_folder: "Pasta do jogo",
    browse: "Procurar…",
    game_folder_note: "A pasta onde está o rose-updater.",
    updater_found: "rose-updater encontrado",
    updater_missing: "rose-updater não encontrado nesta pasta",
    picker_title: "Pasta do jogo (com o rose-updater)",
    frame_gen: "Geração de fotogramas",
    monitor: "Monitor",
    manual: "manual",
    primary: "principal",
    hz: "Hz",
    no_monitors: "Não foi possível detetar os monitores (xrandr); indique a taxa de atualização.",
    fps_cap: "Limite de FPS do jogo",
    fps_calc: "{hz} Hz ÷ {mult} = {fps} fps reais",
    fps_explain: "Ajuste o limite de FPS do jogo para este valor. O ecrã mostra {hz} \
                  fotogramas por segundo, {gen} por cada fotograma do jogo. Abaixo deste \
                  valor, os fotogramas saem irregulares (com solavancos); acima, o jogo fica \
                  só à espera do ecrã. Mudou de multiplicador ou de monitor? Ajuste outra vez. \
                  A sincronização vertical fica a cargo da camada.",
    gen_one: "1 gerado",
    gen_two: "2 gerados",
    warn_try_2x: "Abaixo de ~{min} fps reais, o movimento entre fotogramas é maior e os \
                  artefactos aumentam (cabelo e asas ao rodar a câmara). Neste monitor, o 2x \
                  dá {alt} fps.",
    warn_low: "Abaixo de ~{min} fps reais, o movimento entre fotogramas é maior e os \
               artefactos aumentam. Neste monitor, a geração de fotogramas fica limitada.",
    advanced: "Avançado",
    dumps: "Guardar dumps para diagnóstico (a cada 10 s, em ~/.cache/rose-fsr/dumps)",
    open_logs: "Abrir pasta dos registos",
    play: "Jogar",
    playing: "A jogar",
    save: "Guardar",
    st_closed: "O jogo foi fechado.",
    st_exit: "O updater terminou com o código {code}. Consulte o registo.",
    st_signal: "O updater foi terminado por um sinal.",
    st_watch_err: "Erro ao acompanhar o jogo: {err}",
    st_no_updater: "{path} não tem o rose-updater.",
    st_no_wrapper: "rose-fsr não encontrado em {path}",
    st_launched: "Jogo aberto em {mult}x (através do updater, pid {pid}).",
    st_launch_err: "Não foi possível abrir {path}: {err}",
    st_saved: "Configuração guardada.",
};

const EN_US: Tr = Tr {
    language: "Language",
    title: "Frame generation",
    tagline: "More frames on screen, without touching any game file.",
    game_folder: "Game folder",
    browse: "Browse…",
    game_folder_note: "The folder that contains rose-updater.",
    updater_found: "rose-updater found",
    updater_missing: "rose-updater not found in this folder",
    picker_title: "Game folder (with rose-updater)",
    frame_gen: "Frame generation",
    monitor: "Monitor",
    manual: "manual",
    primary: "primary",
    hz: "Hz",
    no_monitors: "Couldn't detect your monitors (xrandr); enter the refresh rate.",
    fps_cap: "Game FPS cap",
    fps_calc: "{hz} Hz ÷ {mult} = {fps} real fps",
    fps_explain: "Set the game's FPS cap to this value. The screen shows {hz} frames per \
                  second, {gen} for each game frame. Below this value, frames come out uneven \
                  (stutter); above it, the game just waits for the screen. Changed the \
                  multiplier or the monitor? Adjust it again. Vertical sync is handled by the \
                  layer.",
    gen_one: "1 generated",
    gen_two: "2 generated",
    warn_try_2x: "Below ~{min} real fps, motion between frames is larger and artifacts \
                  increase (hair and wings when turning). On this monitor, 2x gives {alt} fps.",
    warn_low: "Below ~{min} real fps, motion between frames is larger and artifacts increase. \
               On this monitor, frame generation is limited.",
    advanced: "Advanced",
    dumps: "Save diagnostic dumps (every 10 s, to ~/.cache/rose-fsr/dumps)",
    open_logs: "Open log folder",
    play: "Play",
    playing: "In game",
    save: "Save",
    st_closed: "The game was closed.",
    st_exit: "The updater exited with code {code}. Check the log.",
    st_signal: "The updater was terminated by a signal.",
    st_watch_err: "Error while tracking the game: {err}",
    st_no_updater: "{path} doesn't contain rose-updater.",
    st_no_wrapper: "rose-fsr not found in {path}",
    st_launched: "Game started at {mult}x (via the updater, pid {pid}).",
    st_launch_err: "Couldn't start {path}: {err}",
    st_saved: "Settings saved.",
};

const EN_GB: Tr = Tr {
    warn_try_2x: "Below ~{min} real fps, motion between frames is larger and artefacts \
                  increase (hair and wings when turning). On this monitor, 2x gives {alt} fps.",
    warn_low: "Below ~{min} real fps, motion between frames is larger and artefacts increase. \
               On this monitor, frame generation is limited.",
    ..EN_US
};

const ES: Tr = Tr {
    language: "Idioma",
    title: "Generación de fotogramas",
    tagline: "Más fotogramas en pantalla, sin tocar ningún archivo del juego.",
    game_folder: "Carpeta del juego",
    browse: "Examinar…",
    game_folder_note: "La carpeta donde está rose-updater.",
    updater_found: "rose-updater encontrado",
    updater_missing: "rose-updater no encontrado en esta carpeta",
    picker_title: "Carpeta del juego (con rose-updater)",
    frame_gen: "Generación de fotogramas",
    monitor: "Monitor",
    manual: "manual",
    primary: "principal",
    hz: "Hz",
    no_monitors: "No se pudieron detectar los monitores (xrandr); indica la frecuencia de \
                  actualización.",
    fps_cap: "Límite de FPS del juego",
    fps_calc: "{hz} Hz ÷ {mult} = {fps} fps reales",
    fps_explain: "Ajusta el límite de FPS del juego a este valor. La pantalla muestra {hz} \
                  fotogramas por segundo, {gen} por cada fotograma del juego. Por debajo de \
                  este valor, los fotogramas salen irregulares (tirones); por encima, el juego \
                  solo espera a la pantalla. ¿Cambiaste de multiplicador o de monitor? Vuelve \
                  a ajustarlo. La sincronización vertical la gestiona la capa.",
    gen_one: "1 generado",
    gen_two: "2 generados",
    warn_try_2x: "Por debajo de ~{min} fps reales, el movimiento entre fotogramas es mayor y \
                  aumentan los artefactos (pelo y alas al girar). En este monitor, 2x da {alt} \
                  fps.",
    warn_low: "Por debajo de ~{min} fps reales, el movimiento entre fotogramas es mayor y \
               aumentan los artefactos. En este monitor, la generación de fotogramas queda \
               limitada.",
    advanced: "Avanzado",
    dumps: "Guardar volcados de diagnóstico (cada 10 s, en ~/.cache/rose-fsr/dumps)",
    open_logs: "Abrir carpeta de registros",
    play: "Jugar",
    playing: "Jugando",
    save: "Guardar",
    st_closed: "El juego se cerró.",
    st_exit: "El updater terminó con el código {code}. Revisa el registro.",
    st_signal: "El updater fue terminado por una señal.",
    st_watch_err: "Error al seguir el juego: {err}",
    st_no_updater: "{path} no contiene rose-updater.",
    st_no_wrapper: "rose-fsr no encontrado en {path}",
    st_launched: "Juego iniciado en {mult}x (mediante el updater, pid {pid}).",
    st_launch_err: "No se pudo iniciar {path}: {err}",
    st_saved: "Configuración guardada.",
};

const IT: Tr = Tr {
    language: "Lingua",
    title: "Generazione di fotogrammi",
    tagline: "Più fotogrammi sullo schermo, senza modificare alcun file del gioco.",
    game_folder: "Cartella del gioco",
    browse: "Sfoglia…",
    game_folder_note: "La cartella che contiene rose-updater.",
    updater_found: "rose-updater trovato",
    updater_missing: "rose-updater non trovato in questa cartella",
    picker_title: "Cartella del gioco (con rose-updater)",
    frame_gen: "Generazione di fotogrammi",
    monitor: "Monitor",
    manual: "manuale",
    primary: "principale",
    hz: "Hz",
    no_monitors: "Impossibile rilevare i monitor (xrandr); inserisci la frequenza di \
                  aggiornamento.",
    fps_cap: "Limite FPS del gioco",
    fps_calc: "{hz} Hz ÷ {mult} = {fps} fps reali",
    fps_explain: "Imposta il limite FPS del gioco su questo valore. Lo schermo mostra {hz} \
                  fotogrammi al secondo, {gen} per ogni fotogramma del gioco. Sotto questo \
                  valore i fotogrammi risultano irregolari (scatti); sopra, il gioco aspetta \
                  solo lo schermo. Hai cambiato moltiplicatore o monitor? Regolalo di nuovo. \
                  La sincronizzazione verticale è gestita dal layer.",
    gen_one: "1 generato",
    gen_two: "2 generati",
    warn_try_2x: "Sotto ~{min} fps reali il movimento tra i fotogrammi è maggiore e gli \
                  artefatti aumentano (capelli e ali durante le rotazioni). Su questo monitor \
                  il 2x dà {alt} fps.",
    warn_low: "Sotto ~{min} fps reali il movimento tra i fotogrammi è maggiore e gli artefatti \
               aumentano. Su questo monitor la generazione di fotogrammi è limitata.",
    advanced: "Avanzate",
    dumps: "Salva dump diagnostici (ogni 10 s, in ~/.cache/rose-fsr/dumps)",
    open_logs: "Apri la cartella dei log",
    play: "Gioca",
    playing: "In gioco",
    save: "Salva",
    st_closed: "Il gioco è stato chiuso.",
    st_exit: "L'updater è terminato con codice {code}. Controlla il log.",
    st_signal: "L'updater è stato terminato da un segnale.",
    st_watch_err: "Errore nel monitorare il gioco: {err}",
    st_no_updater: "{path} non contiene rose-updater.",
    st_no_wrapper: "rose-fsr non trovato in {path}",
    st_launched: "Gioco avviato a {mult}x (tramite l'updater, pid {pid}).",
    st_launch_err: "Impossibile avviare {path}: {err}",
    st_saved: "Impostazioni salvate.",
};

const JA: Tr = Tr {
    language: "言語",
    title: "フレーム生成",
    tagline: "ゲームのファイルには一切手を加えずに、画面のフレーム数を増やします。",
    game_folder: "ゲームフォルダー",
    browse: "参照…",
    game_folder_note: "rose-updater があるフォルダーです。",
    updater_found: "rose-updater が見つかりました",
    updater_missing: "このフォルダーに rose-updater がありません",
    picker_title: "ゲームフォルダー（rose-updater がある場所）",
    frame_gen: "フレーム生成",
    monitor: "モニター",
    manual: "手動",
    primary: "メイン",
    hz: "Hz",
    no_monitors: "モニターを検出できませんでした（xrandr）。リフレッシュレートを入力してください。",
    fps_cap: "ゲームの FPS 上限",
    fps_calc: "{hz} Hz ÷ {mult} = 実際の {fps} fps",
    fps_explain: "ゲームの FPS 上限をこの値に設定してください。画面には毎秒 {hz} \
                  フレームが表示され、ゲームの 1 フレームごとに {gen}されます。この値より\
                  低いとフレームの間隔が不均一になり（カクつき）、高いとゲームは画面を待つ\
                  だけになります。倍率やモニターを変えたら、もう一度設定してください。\
                  垂直同期はレイヤーが行います。",
    gen_one: "1 フレームが生成",
    gen_two: "2 フレームが生成",
    warn_try_2x: "実際の fps が約 {min} を下回ると、フレーム間の動きが大きくなり、\
                  アーティファクトが増えます（回転時の髪や翼など）。このモニターでは 2x で \
                  {alt} fps になります。",
    warn_low: "実際の fps が約 {min} を下回ると、フレーム間の動きが大きくなり、\
               アーティファクトが増えます。このモニターではフレーム生成の効果が限られます。",
    advanced: "詳細設定",
    dumps: "診断用のダンプを保存（10 秒ごと、~/.cache/rose-fsr/dumps）",
    open_logs: "ログフォルダーを開く",
    play: "プレイ",
    playing: "プレイ中",
    save: "保存",
    st_closed: "ゲームが終了しました。",
    st_exit: "updater がコード {code} で終了しました。ログを確認してください。",
    st_signal: "updater がシグナルで終了しました。",
    st_watch_err: "ゲームの監視中にエラーが発生しました: {err}",
    st_no_updater: "{path} に rose-updater がありません。",
    st_no_wrapper: "{path} に rose-fsr が見つかりません",
    st_launched: "{mult}x でゲームを起動しました（updater 経由、pid {pid}）。",
    st_launch_err: "{path} を起動できませんでした: {err}",
    st_saved: "設定を保存しました。",
};

const TL: Tr = Tr {
    language: "Wika",
    title: "Pagbuo ng mga frame",
    tagline: "Mas maraming frame sa screen, nang hindi binabago ang anumang file ng laro.",
    game_folder: "Folder ng laro",
    browse: "Mag-browse…",
    game_folder_note: "Ang folder kung nasaan ang rose-updater.",
    updater_found: "Nakita ang rose-updater",
    updater_missing: "Walang rose-updater sa folder na ito",
    picker_title: "Folder ng laro (may rose-updater)",
    frame_gen: "Pagbuo ng mga frame",
    monitor: "Monitor",
    manual: "mano-mano",
    primary: "pangunahin",
    hz: "Hz",
    no_monitors: "Hindi ma-detect ang mga monitor (xrandr); ilagay ang refresh rate.",
    fps_cap: "Limitasyon ng FPS ng laro",
    fps_calc: "{hz} Hz ÷ {mult} = {fps} totoong fps",
    fps_explain: "Itakda ang limitasyon ng FPS ng laro sa halagang ito. Nagpapakita ang screen \
                  ng {hz} frame bawat segundo, {gen} para sa bawat frame ng laro. Kapag mas \
                  mababa rito, hindi pantay ang mga frame (pautal-utal); kapag mas mataas, \
                  naghihintay lang ang laro sa screen. Binago mo ba ang multiplier o ang \
                  monitor? Itakda ulit. Ang layer ang bahala sa vertical sync.",
    gen_one: "1 ang binuo",
    gen_two: "2 ang binuo",
    warn_try_2x: "Kapag mas mababa sa ~{min} totoong fps, mas malaki ang galaw sa pagitan ng \
                  mga frame at dumarami ang artifact (buhok at pakpak kapag umiikot). Sa \
                  monitor na ito, {alt} fps ang ibinibigay ng 2x.",
    warn_low: "Kapag mas mababa sa ~{min} totoong fps, mas malaki ang galaw sa pagitan ng mga \
               frame at dumarami ang artifact. Sa monitor na ito, limitado ang pagbuo ng mga \
               frame.",
    advanced: "Advanced",
    dumps: "I-save ang mga diagnostic dump (bawat 10 s, sa ~/.cache/rose-fsr/dumps)",
    open_logs: "Buksan ang folder ng mga log",
    play: "Maglaro",
    playing: "Naglalaro",
    save: "I-save",
    st_closed: "Isinara ang laro.",
    st_exit: "Natapos ang updater na may code {code}. Tingnan ang log.",
    st_signal: "Pinahinto ng isang signal ang updater.",
    st_watch_err: "Error habang sinusubaybayan ang laro: {err}",
    st_no_updater: "Walang rose-updater sa {path}.",
    st_no_wrapper: "Hindi nakita ang rose-fsr sa {path}",
    st_launched: "Nabuksan ang laro sa {mult}x (sa pamamagitan ng updater, pid {pid}).",
    st_launch_err: "Hindi mabuksan ang {path}: {err}",
    st_saved: "Na-save ang mga setting.",
};

const RU: Tr = Tr {
    language: "Язык",
    title: "Генерация кадров",
    tagline: "Больше кадров на экране — без изменения файлов игры.",
    game_folder: "Папка игры",
    browse: "Обзор…",
    game_folder_note: "Папка, в которой находится rose-updater.",
    updater_found: "rose-updater найден",
    updater_missing: "В этой папке нет rose-updater",
    picker_title: "Папка игры (с rose-updater)",
    frame_gen: "Генерация кадров",
    monitor: "Монитор",
    manual: "вручную",
    primary: "основной",
    hz: "Гц",
    no_monitors: "Не удалось определить мониторы (xrandr); укажите частоту обновления.",
    fps_cap: "Ограничение FPS в игре",
    fps_calc: "{hz} Гц ÷ {mult} = {fps} реальных fps",
    fps_explain: "Установите ограничение FPS в игре на это значение. Экран показывает {hz} \
                  кадров в секунду: {gen} на каждый кадр игры. Ниже этого значения кадры идут \
                  неравномерно (рывки); выше — игра просто ждёт экран. Сменили множитель или \
                  монитор? Настройте снова. Вертикальной синхронизацией занимается слой.",
    gen_one: "1 сгенерированный",
    gen_two: "2 сгенерированных",
    warn_try_2x: "Ниже ~{min} реальных fps движение между кадрами больше и артефактов \
                  становится больше (волосы и крылья при поворотах). На этом мониторе 2x даёт \
                  {alt} fps.",
    warn_low: "Ниже ~{min} реальных fps движение между кадрами больше и артефактов становится \
               больше. На этом мониторе генерация кадров ограничена.",
    advanced: "Дополнительно",
    dumps: "Сохранять дампы для диагностики (каждые 10 с, в ~/.cache/rose-fsr/dumps)",
    open_logs: "Открыть папку журналов",
    play: "Играть",
    playing: "В игре",
    save: "Сохранить",
    st_closed: "Игра закрыта.",
    st_exit: "Updater завершился с кодом {code}. Посмотрите журнал.",
    st_signal: "Updater был завершён сигналом.",
    st_watch_err: "Ошибка при отслеживании игры: {err}",
    st_no_updater: "В {path} нет rose-updater.",
    st_no_wrapper: "rose-fsr не найден в {path}",
    st_launched: "Игра запущена в режиме {mult}x (через updater, pid {pid}).",
    st_launch_err: "Не удалось запустить {path}: {err}",
    st_saved: "Настройки сохранены.",
};

const ZH_CN: Tr = Tr {
    language: "语言",
    title: "帧生成",
    tagline: "在不修改任何游戏文件的情况下，让屏幕显示更多帧。",
    game_folder: "游戏文件夹",
    browse: "浏览…",
    game_folder_note: "rose-updater 所在的文件夹。",
    updater_found: "已找到 rose-updater",
    updater_missing: "此文件夹中没有 rose-updater",
    picker_title: "游戏文件夹（含 rose-updater）",
    frame_gen: "帧生成",
    monitor: "显示器",
    manual: "手动",
    primary: "主显示器",
    hz: "Hz",
    no_monitors: "无法检测显示器（xrandr），请输入刷新率。",
    fps_cap: "游戏 FPS 上限",
    fps_calc: "{hz} Hz ÷ {mult} = 实际 {fps} fps",
    fps_explain: "请将游戏的 FPS 上限设为此值。屏幕每秒显示 {hz} 帧，游戏每 1 帧对应{gen}。\
                  低于此值，帧间隔会不均匀（卡顿）；高于此值，游戏只会等待屏幕。更换了倍数或\
                  显示器？请重新设置。垂直同步由图层负责。",
    gen_one: "生成 1 帧",
    gen_two: "生成 2 帧",
    warn_try_2x: "实际帧率低于约 {min} fps 时，帧间运动更大，伪影会增多（转动时的头发和翅膀）。\
                  在此显示器上，2x 可达 {alt} fps。",
    warn_low: "实际帧率低于约 {min} fps 时，帧间运动更大，伪影会增多。在此显示器上，帧生成效果\
               有限。",
    advanced: "高级",
    dumps: "保存诊断转储（每 10 秒，保存到 ~/.cache/rose-fsr/dumps）",
    open_logs: "打开日志文件夹",
    play: "开始游戏",
    playing: "游戏中",
    save: "保存",
    st_closed: "游戏已关闭。",
    st_exit: "updater 以代码 {code} 退出。请查看日志。",
    st_signal: "updater 被信号终止。",
    st_watch_err: "跟踪游戏时出错：{err}",
    st_no_updater: "{path} 中没有 rose-updater。",
    st_no_wrapper: "在 {path} 中找不到 rose-fsr",
    st_launched: "已以 {mult}x 启动游戏（通过 updater，pid {pid}）。",
    st_launch_err: "无法启动 {path}：{err}",
    st_saved: "设置已保存。",
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locale() {
        assert_eq!(Lang::from_locale("pt_BR.UTF-8"), Lang::PtBr);
        assert_eq!(Lang::from_locale("pt_PT.UTF-8"), Lang::PtPt);
        assert_eq!(Lang::from_locale("pt"), Lang::PtBr);
        assert_eq!(Lang::from_locale("en_GB.UTF-8"), Lang::EnGb);
        assert_eq!(Lang::from_locale("en_US"), Lang::EnUs);
        assert_eq!(Lang::from_locale("es_MX.UTF-8"), Lang::Es);
        assert_eq!(Lang::from_locale("ja_JP.UTF-8"), Lang::Ja);
        assert_eq!(Lang::from_locale("fil_PH"), Lang::Tl);
        assert_eq!(Lang::from_locale("ru_RU.UTF-8@euro"), Lang::Ru);
        assert_eq!(Lang::from_locale("zh_CN.UTF-8"), Lang::ZhCn);
        assert_eq!(Lang::from_locale("de_DE.UTF-8"), Lang::EnUs);
        for l in Lang::ALL {
            assert_eq!(Lang::from_code(l.code()), Some(l));
        }
    }

    /// Cada tradução tem os mesmos marcadores que a original.
    #[test]
    fn placeholders() {
        fn marks(s: &str) -> Vec<String> {
            let mut v: Vec<String> = s
                .split('{')
                .skip(1)
                .filter_map(|p| p.split_once('}').map(|x| x.0.to_owned()))
                .collect();
            v.sort();
            v
        }
        let base = Lang::PtBr.tr();
        let fields = |t: &Tr| {
            vec![
                t.fps_calc,
                t.fps_explain,
                t.warn_try_2x,
                t.warn_low,
                t.st_exit,
                t.st_watch_err,
                t.st_no_updater,
                t.st_no_wrapper,
                t.st_launched,
                t.st_launch_err,
            ]
        };
        for l in Lang::ALL {
            for (a, b) in fields(base).iter().zip(fields(l.tr())) {
                assert_eq!(marks(a), marks(b), "{:?}: {b}", l);
            }
        }
    }

    #[test]
    fn numbers() {
        assert_eq!(Lang::PtBr.num(82.4, 1), "82,4");
        assert_eq!(Lang::EnUs.num(82.4, 1), "82.4");
        assert_eq!(fill("{a} e {b}", &[("a", "1"), ("b", "2")]), "1 e 2");
    }
}
