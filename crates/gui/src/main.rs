//! rose-fsr-gui: configura e abre o jogo com a geração de quadros.
//!
//! Escolhe a pasta do jogo, o multiplicador (2x ou 3x) e o monitor; mostra o
//! fps que o jogo deve ter (refresh ÷ multiplicador) e roda
//! `rose-updater --exe <rose-fsr>` na pasta do jogo, com as variáveis da
//! camada. Portátil: lembra as escolhas em `rose-fsr-gui.conf`, ao lado do
//! executável (a pasta `dist/` pode ir para qualquer lugar).

mod i18n;
mod theme;
mod wl_icon;

use eframe::egui;
use i18n::{Lang, Tr, fill};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc;
use std::time::Duration;

/// Abaixo disto (fps reais do jogo) o movimento entre quadros cresce e os
/// artefatos aparecem mais (medido nos testes: x3 a 55 fps já mostra mais).
const MIN_GOOD_FPS: f32 = 50.0;

struct Monitor {
    name: String,
    hz: f32,
    primary: bool,
}

/// Monitores ligados e o refresh do modo atual, pelo `xrandr` (no Wayland
/// responde pelo XWayland, com os mesmos modos).
fn detect_monitors() -> Vec<Monitor> {
    let Ok(out) = Command::new("xrandr").arg("--current").output() else {
        return Vec::new();
    };
    parse_xrandr(&String::from_utf8_lossy(&out.stdout))
}

fn parse_xrandr(text: &str) -> Vec<Monitor> {
    let mut mons: Vec<Monitor> = Vec::new();
    let mut cur: Option<(String, bool)> = None;
    for line in text.lines() {
        if !line.starts_with(' ') {
            let mut it = line.split_whitespace();
            cur = match (it.next(), it.next()) {
                (Some(name), Some("connected")) => {
                    Some((name.to_string(), line.contains(" connected primary")))
                }
                _ => None,
            };
            continue;
        }
        let Some((name, primary)) = &cur else {
            continue;
        };
        // Modo atual: a taxa marcada com '*' (ex.: "164.78*+").
        if let Some(tok) = line.split_whitespace().find(|t| t.contains('*'))
            && let Ok(hz) = tok.trim_end_matches(['*', '+']).parse::<f32>()
        {
            mons.push(Monitor {
                name: name.clone(),
                hz,
                primary: *primary,
            });
            cur = None;
        }
    }
    mons
}

/// Configuração portátil: junto do executável.
fn portable_config() -> PathBuf {
    dist_dir().join("rose-fsr-gui.conf")
}

/// `~/.config/rose-fsr/gui.conf`: a das versões anteriores (lida uma vez e
/// copiada para a portátil) e a reserva quando a pasta do app não aceita
/// escrita.
fn user_config() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("rose-fsr").join("gui.conf"))
}

/// Pasta deste executável (onde ficam `rose-fsr` e `layer/`).
fn dist_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| std::fs::canonicalize(p).ok())
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Indicador desenhado (a fonte embutida do egui não tem ✔/✘): visto verde
/// quando a pasta tem o rose-updater, xis vermelho quando não.
fn status_mark(ui: &mut egui::Ui, ok: bool, tr: &Tr) {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(16.0, 16.0), egui::Sense::hover());
    let p = ui.painter();
    let c = rect.center();
    let at = |x: f32, y: f32| c + egui::vec2(x, y);
    if ok {
        let s = egui::Stroke::new(2.5, theme::OK);
        p.line_segment([at(-6.0, 0.0), at(-2.0, 4.5)], s);
        p.line_segment([at(-2.0, 4.5), at(6.0, -5.0)], s);
    } else {
        let s = egui::Stroke::new(2.5, theme::ROSE_DEEP);
        p.line_segment([at(-5.0, -5.0), at(5.0, 5.0)], s);
        p.line_segment([at(-5.0, 5.0), at(5.0, -5.0)], s);
    }
    resp.on_hover_text(if ok {
        tr.updater_found
    } else {
        tr.updater_missing
    });
}

/// Última mensagem de estado, mostrada no idioma atual (troca junto com ele).
enum Status {
    Closed,
    Exit(i32),
    Signal,
    WatchErr(String),
    NoUpdater(PathBuf),
    NoWrapper(PathBuf),
    Launched { mult: u32, pid: u32 },
    LaunchErr(PathBuf, String),
    Saved,
}

impl Status {
    fn text(&self, tr: &Tr) -> String {
        match self {
            Status::Closed => tr.st_closed.to_owned(),
            Status::Exit(c) => fill(tr.st_exit, &[("code", &c.to_string())]),
            Status::Signal => tr.st_signal.to_owned(),
            Status::WatchErr(e) => fill(tr.st_watch_err, &[("err", e)]),
            Status::NoUpdater(p) => fill(tr.st_no_updater, &[("path", &p.display().to_string())]),
            Status::NoWrapper(p) => fill(tr.st_no_wrapper, &[("path", &p.display().to_string())]),
            Status::Launched { mult, pid } => fill(
                tr.st_launched,
                &[("mult", &mult.to_string()), ("pid", &pid.to_string())],
            ),
            Status::LaunchErr(p, e) => fill(
                tr.st_launch_err,
                &[("path", &p.display().to_string()), ("err", e)],
            ),
            Status::Saved => tr.st_saved.to_owned(),
        }
    }
}

struct App {
    game_dir: String,
    mult: u32,
    monitors: Vec<Monitor>,
    /// Índice em `monitors`, ou None = valor manual.
    monitor: Option<usize>,
    manual_hz: f32,
    /// Jogo aberto por nós: o PID do updater e como ele terminou (status
    /// bruto do waitpid), se já terminou. O updater sai logo depois de abrir
    /// o jogo; como a GUI é subreaper, o jogo passa a ser filho dela.
    watch: Option<(i32, Option<i32>)>,
    status: Option<Status>,
    lang: Lang,
    /// Diálogo de pasta aberto (numa thread: a janela continua respondendo).
    picker: Option<mpsc::Receiver<Option<PathBuf>>>,
    /// O mascote do cabeçalho.
    mascot: Option<egui::TextureHandle>,
    /// Ícone da janela enviado ao compositor Wayland (precisa ficar vivo).
    wl_icon: Option<wl_icon::WindowIcon>,
}

fn load_mascot(ctx: &egui::Context) -> Option<egui::TextureHandle> {
    let img = image::load_from_memory(include_bytes!("../assets/mascot.png"))
        .ok()?
        .into_rgba8();
    let size = [img.width() as usize, img.height() as usize];
    Some(ctx.load_texture(
        "mascote",
        egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw()),
        egui::TextureOptions::LINEAR,
    ))
}

impl App {
    fn new(ctx: &egui::Context) -> Self {
        let monitors = detect_monitors();
        let mut app = App {
            game_dir: String::new(),
            mult: 2,
            monitor: monitors
                .iter()
                .position(|m| m.primary)
                .or((!monitors.is_empty()).then_some(0)),
            manual_hz: 60.0,
            monitors,
            watch: None,
            status: None,
            lang: Lang::from_env(),
            picker: None,
            wl_icon: None,
            mascot: load_mascot(ctx),
        };
        // Só havia a configuração antiga: passa a valer a portátil.
        if app.load() == Some(false) {
            app.save_config();
        }
        theme::install(ctx, app.lang);
        if app.game_dir.is_empty()
            && let Ok(cwd) = std::env::current_dir()
            && cwd.join("rose-updater").is_file()
        {
            app.game_dir = cwd.display().to_string();
        }
        app
    }

    /// Lê a configuração: a portátil, senão a de `~/.config`. Devolve se
    /// veio da portátil (None = nenhuma).
    fn load(&mut self) -> Option<bool> {
        let (text, portable) = match std::fs::read_to_string(portable_config()) {
            Ok(t) => (t, true),
            Err(_) => (std::fs::read_to_string(user_config()?).ok()?, false),
        };
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let v = v.trim();
            match k.trim() {
                "game_dir" => self.game_dir = v.to_string(),
                "lang" => {
                    if let Some(l) = Lang::from_code(v) {
                        self.lang = l;
                    }
                }
                "mult" => {
                    if let Ok(m @ 2..=3) = v.parse() {
                        self.mult = m;
                    }
                }
                "monitor" => {
                    if let Some(i) = self.monitors.iter().position(|m| m.name == v) {
                        self.monitor = Some(i);
                    }
                }
                "manual_hz" => {
                    if let Ok(hz) = v.parse::<f32>() {
                        self.manual_hz = hz.clamp(30.0, 500.0);
                    }
                }
                // Manual por escolha, ou o monitor salvo não está mais ligado.
                "use_manual" if v == "1" || self.monitors.is_empty() => self.monitor = None,
                _ => {}
            }
        }
        Some(portable)
    }

    fn save_config(&self) {
        let monitor = self
            .monitor
            .and_then(|i| self.monitors.get(i))
            .map_or("", |m| m.name.as_str());
        let text = format!(
            "lang={}\ngame_dir={}\nmult={}\nmonitor={}\nuse_manual={}\nmanual_hz={}\n",
            self.lang.code(),
            self.game_dir,
            self.mult,
            monitor,
            self.monitor.is_none() as u8,
            self.manual_hz,
        );
        if std::fs::write(portable_config(), &text).is_err()
            && let Some(p) = user_config()
        {
            // Pasta do app só de leitura: fica no perfil do usuário.
            if let Some(dir) = p.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = std::fs::write(p, text);
        }
    }

    fn hz(&self) -> f32 {
        self.monitor
            .and_then(|i| self.monitors.get(i))
            .map_or(self.manual_hz, |m| m.hz)
    }

    /// Se o jogo ainda está aberto: há algum processo filho vivo (o updater,
    /// ou o jogo que ele deixou órfão e veio parar aqui). Recolhe os que
    /// terminaram; quando não sobra nenhum, mostra como o updater terminou.
    fn running(&mut self) -> bool {
        let Some((updater, updater_st)) = self.watch.as_mut() else {
            return false;
        };
        loop {
            let mut st = 0;
            // SAFETY: waitpid só escreve no inteiro passado.
            let pid = unsafe { libc::waitpid(-1, &mut st, libc::WNOHANG) };
            if pid == *updater {
                *updater_st = Some(st);
            } else if pid > 0 {
                // O jogo (ou outro processo aberto pelo updater).
            } else if pid == 0 {
                return true;
            } else {
                let err = std::io::Error::last_os_error();
                match err.raw_os_error() {
                    Some(libc::EINTR) => continue,
                    Some(libc::ECHILD) => break,
                    _ => {
                        self.status = Some(Status::WatchErr(err.to_string()));
                        self.watch = None;
                        return false;
                    }
                }
            }
        }
        self.status = Some(match *updater_st {
            Some(st) if libc::WIFSIGNALED(st) => Status::Signal,
            Some(st) if libc::WEXITSTATUS(st) != 0 => Status::Exit(libc::WEXITSTATUS(st)),
            _ => Status::Closed,
        });
        self.watch = None;
        false
    }

    /// Abre o seletor de pasta do sistema (xdg-desktop-portal).
    fn pick_folder(&mut self, ctx: &egui::Context) {
        let (tx, rx) = mpsc::channel();
        let start = PathBuf::from(self.game_dir.trim());
        let ctx = ctx.clone();
        let title = self.lang.tr().picker_title;
        std::thread::spawn(move || {
            let mut d = rfd::FileDialog::new().set_title(title);
            if start.is_dir() {
                d = d.set_directory(&start);
            }
            let _ = tx.send(d.pick_folder());
            ctx.request_repaint();
        });
        self.picker = Some(rx);
    }

    fn poll_picker(&mut self) {
        let Some(rx) = &self.picker else {
            return;
        };
        match rx.try_recv() {
            Ok(Some(dir)) => {
                self.status =
                    (!dir.join("rose-updater").is_file()).then(|| Status::NoUpdater(dir.clone()));
                self.game_dir = dir.display().to_string();
                self.picker = None;
            }
            // Cancelado, ou a thread do diálogo falhou.
            Ok(None) | Err(mpsc::TryRecvError::Disconnected) => self.picker = None,
            Err(mpsc::TryRecvError::Empty) => {}
        }
    }

    fn launch(&mut self) {
        let game = PathBuf::from(self.game_dir.trim());
        let updater = game.join("rose-updater");
        let wrapper = dist_dir().join("rose-fsr");
        if !wrapper.is_file() {
            self.status = Some(Status::NoWrapper(wrapper));
            return;
        }
        self.save_config();
        let mut cmd = Command::new(&updater);
        cmd.arg("--exe")
            .arg(&wrapper)
            .current_dir(&game)
            .env("ROSE_FSR_MULT", self.mult.to_string())
            .env("ROSE_FSR_PRESENT_MODE", "fifo")
            .env_remove("ROSE_FSR_DISABLE");
        match cmd.spawn() {
            Ok(c) => {
                self.status = Some(Status::Launched {
                    mult: self.mult,
                    pid: c.id(),
                });
                // Não esperamos pelo Child: running() recolhe com waitpid(-1).
                self.watch = Some((c.id() as i32, None));
            }
            Err(e) => self.status = Some(Status::LaunchErr(updater, e.to_string())),
        }
    }
}

impl App {
    /// Seletor de idioma (nomes de cada idioma nele mesmo).
    fn language_picker(&mut self, ui: &mut egui::Ui) {
        let before = self.lang;
        egui::ComboBox::from_id_salt("lang")
            .selected_text(self.lang.native_name())
            .width(170.0)
            .show_ui(ui, |ui| {
                for l in Lang::ALL {
                    ui.selectable_value(&mut self.lang, l, l.native_name());
                }
            })
            .response
            .on_hover_text(self.lang.tr().language);
        if self.lang != before {
            theme::set_fonts(ui.ctx(), self.lang);
            self.save_config();
        }
    }

    /// Mascote e título, como o cabeçalho do rose_calc.
    fn masthead(&self, ui: &mut egui::Ui) {
        let tr = self.lang.tr();
        ui.horizontal(|ui| {
            if let Some(t) = &self.mascot {
                let h = 112.0;
                let size = t.resolution_vec2() * (h / t.resolution_vec2().y);
                ui.add(egui::Image::new((t.id(), size)));
                ui.add_space(10.0);
            }
            ui.vertical(|ui| {
                ui.set_max_width(ui.available_width());
                ui.add_space(24.0);
                ui.label(theme::title("ROSE Online", 18.0, theme::ROSE));
                // Títulos longos (italiano, tagalo) quebram em duas linhas.
                let size = if tr.title.chars().count() > 20 {
                    30.0
                } else {
                    36.0
                };
                ui.add(egui::Label::new(theme::title(tr.title, size, theme::PARCHMENT)).wrap());
            });
        });
    }

    fn settings(&mut self, ui: &mut egui::Ui) {
        let lang = self.lang;
        let tr = lang.tr();
        ui.label(theme::label(tr.game_folder));
        // Da direita para a esquerda: o botão (largura muda com o idioma) e o
        // indicador primeiro, o campo ocupa o resto.
        // Altura de uma linha: sem isso o layout ocupa o painel inteiro.
        let row = egui::vec2(ui.available_width(), 34.0);
        ui.allocate_ui_with_layout(
            row,
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| {
                let ok = Path::new(self.game_dir.trim())
                    .join("rose-updater")
                    .is_file();
                status_mark(ui, ok, tr);
                let open = self.picker.is_some();
                if ui
                    .add_enabled(
                        !open,
                        egui::Button::new(theme::label(tr.browse).size(15.0))
                            .min_size(egui::vec2(96.0, 32.0)),
                    )
                    .clicked()
                {
                    self.pick_folder(ui.ctx());
                }
                ui.add(
                    egui::TextEdit::singleline(&mut self.game_dir)
                        .margin(egui::vec2(10.0, 7.0))
                        .desired_width(ui.available_width()),
                );
            },
        );
        ui.label(theme::note(tr.game_folder_note));

        theme::rule(ui);
        ui.label(theme::label(tr.frame_gen));
        ui.horizontal(|ui| {
            for m in [2, 3] {
                if theme::chip(ui, self.mult == m, &format!("{m}x")).clicked() {
                    self.mult = m;
                }
            }
        });

        ui.add_space(10.0);
        ui.label(theme::label(tr.monitor));
        ui.horizontal(|ui| {
            let current = match self.monitor.and_then(|i| self.monitors.get(i)) {
                Some(m) => format!("{} ({} {})", m.name, lang.num(m.hz, 0), tr.hz),
                None => tr.manual.to_string(),
            };
            egui::ComboBox::from_id_salt("monitor")
                .selected_text(current)
                .width(220.0)
                .show_ui(ui, |ui| {
                    for (i, m) in self.monitors.iter().enumerate() {
                        let mut label = format!("{} ({} {})", m.name, lang.num(m.hz, 2), tr.hz);
                        if m.primary {
                            label = format!("{label}, {}", tr.primary);
                        }
                        ui.selectable_value(&mut self.monitor, Some(i), label);
                    }
                    ui.selectable_value(&mut self.monitor, None, tr.manual);
                });
            if self.monitor.is_none() {
                ui.add(
                    egui::DragValue::new(&mut self.manual_hz)
                        .range(30.0..=500.0)
                        .speed(1.0)
                        .suffix(format!(" {}", tr.hz)),
                );
            }
        });
        if self.monitors.is_empty() {
            ui.label(theme::note(tr.no_monitors));
        }

        theme::rule(ui);
        let hz = self.hz();
        let fps = hz / self.mult as f32;
        let hz_s = lang.num(hz, 0);
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.label(theme::label(tr.fps_cap));
                ui.label(theme::note(fill(
                    tr.fps_calc,
                    &[
                        ("hz", &hz_s),
                        ("mult", &self.mult.to_string()),
                        ("fps", &lang.num(fps, 1)),
                    ],
                )));
            });
            // "fps" na linha de base do número.
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Max), |ui| {
                ui.label(theme::title("fps", 18.0, theme::INK_SOFT));
                ui.label(theme::title(
                    format!("{:.0}", fps.floor()),
                    40.0,
                    theme::ROSE_DEEP,
                ));
            });
        });
        ui.add_space(4.0);
        let gen_text = if self.mult == 2 {
            tr.gen_one
        } else {
            tr.gen_two
        };
        ui.label(
            egui::RichText::new(fill(tr.fps_explain, &[("hz", &hz_s), ("gen", gen_text)]))
                .size(14.0)
                .color(theme::INK),
        );
        if fps < MIN_GOOD_FPS {
            ui.add_space(4.0);
            let alt = hz / 2.0;
            let min = format!("{MIN_GOOD_FPS:.0}");
            let msg = if self.mult == 3 && alt >= MIN_GOOD_FPS {
                fill(
                    tr.warn_try_2x,
                    &[("min", &min), ("alt", &format!("{alt:.0}"))],
                )
            } else {
                fill(tr.warn_low, &[("min", &min)])
            };
            ui.label(theme::strong(msg).size(14.0).color(theme::ROSE_DEEP));
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.poll_picker();
        let running = self.running();
        if running {
            ui.ctx().request_repaint_after(Duration::from_millis(500));
        }
        egui::CentralPanel::default()
            .frame(egui::Frame::new())
            .show(ui, |ui| {
                theme::paint_background(ui);
                egui::ScrollArea::vertical().show(ui, |ui| {
                    egui::Frame::new()
                        .inner_margin(egui::Margin {
                            left: 26,
                            right: 30,
                            top: 18,
                            bottom: 26,
                        })
                        .show(ui, |ui| {
                            ui.allocate_ui_with_layout(
                                egui::vec2(ui.available_width(), 30.0),
                                egui::Layout::right_to_left(egui::Align::Min),
                                |ui| self.language_picker(ui),
                            );
                            self.masthead(ui);
                            ui.add_space(18.0);
                            theme::card().show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                self.settings(ui);
                            });
                            ui.add_space(22.0);

                            let can = !running
                                && Path::new(self.game_dir.trim())
                                    .join("rose-updater")
                                    .is_file();
                            let tr = self.lang.tr();
                            ui.horizontal(|ui| {
                                let label = if running { tr.playing } else { tr.play };
                                if theme::primary(ui, can, label).clicked() {
                                    self.launch();
                                }
                                ui.add_space(6.0);
                                if !running && theme::secondary(ui, tr.save).clicked() {
                                    self.save_config();
                                    self.status = Some(Status::Saved);
                                }
                            });
                            if let Some(st) = &self.status {
                                ui.add_space(8.0);
                                ui.label(
                                    egui::RichText::new(st.text(tr))
                                        .size(15.0)
                                        .color(theme::PARCHMENT_DIM),
                                );
                            }
                        });
                });
            });
    }
}

/// Ícone do app (o mascote), embutido.
const ICON_PNG: &[u8] = include_bytes!("../assets/icon.png");

fn main() -> eframe::Result {
    // O updater abre o jogo e sai; sem isto o jogo iria para o systemd e
    // pareceria fechado. Assim ele vira nosso filho e dá para acompanhá-lo.
    // SAFETY: prctl com argumentos inteiros, sem ponteiros.
    unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("ROSE FSR")
            .with_app_id("rose-fsr-gui")
            .with_inner_size([600.0, 830.0])
            .with_min_inner_size([520.0, 480.0])
            // Vale no X11; no Wayland, wl_icon::set (ou o .desktop instalado).
            .with_icon(eframe::icon_data::from_png_bytes(ICON_PNG).expect("ícone embutido")),
        ..Default::default()
    };
    eframe::run_native(
        "ROSE FSR",
        options,
        Box::new(|cc| {
            let mut app = App::new(&cc.egui_ctx);
            app.wl_icon = wl_icon::set(cc, ICON_PNG);
            Ok(Box::new(app))
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xrandr() {
        let text = "Screen 0: minimum 16 x 16, current 3840 x 1440, maximum 32767 x 32767
DP-2 connected primary 2560x1440+0+0 (normal left inverted right x axis y axis) 698mm x 393mm
   2560x1440    164.78*+
   1920x1080     59.96
HDMI-A-1 connected 1280x800+2560+0 left (normal left inverted right x axis y axis) 800mm x 1280mm
   800x1280      59.93*+
DP-1 disconnected (normal left inverted right x axis y axis)
";
        let m = parse_xrandr(text);
        assert_eq!(m.len(), 2);
        assert_eq!(m[0].name, "DP-2");
        assert!(m[0].primary && (m[0].hz - 164.78).abs() < 1e-3);
        assert_eq!(m[1].name, "HDMI-A-1");
        assert!(!m[1].primary && (m[1].hz - 59.93).abs() < 1e-3);
    }
}
