//! rose-fsr: wrapper chamado pelo `rose-updater --exe ...`.
//!
//! Liga a camada Vulkan `VK_LAYER_ROSE_fsr` via variáveis de ambiente e faz
//! `exec` do `trose` original (mesmo PID, mesmos argumentos). Nenhum arquivo
//! do jogo é alterado.
//!
//! Variáveis opcionais:
//!   ROSE_FSR_GAME       caminho do executável do jogo (padrão: ./trose no cwd)
//!   ROSE_FSR_LAYER_DIR  pasta com o manifesto da camada (padrão: <dir do rose-fsr>/layer)
//!   ROSE_FSR_DISABLE=1  executa o jogo sem a camada

use std::env;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

const LAYER_NAME: &str = "VK_LAYER_ROSE_fsr";
const LAYER_MANIFEST: &str = "VkLayer_rose_fsr.json";

fn cache_dir() -> PathBuf {
    let base = env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .unwrap_or_else(env::temp_dir);
    base.join("rose-fsr")
}

struct Log(Option<fs::File>);

/// Guarda os logs das últimas execuções: x.log -> x.1.log -> ... -> x.4.log.
fn rotate_logs(dir: &Path) {
    const KEEP: u32 = 4;
    for name in ["launcher", "layer"] {
        let path = |i: u32| {
            if i == 0 {
                dir.join(format!("{name}.log"))
            } else {
                dir.join(format!("{name}.{i}.log"))
            }
        };
        for i in (0..KEEP).rev() {
            let _ = fs::rename(path(i), path(i + 1));
        }
    }
}

impl Log {
    fn open() -> Self {
        let dir = cache_dir();
        let _ = fs::create_dir_all(&dir);
        rotate_logs(&dir);
        Log(OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(dir.join("launcher.log"))
            .ok())
    }

    fn line(&mut self, msg: impl AsRef<str>) {
        let msg = msg.as_ref();
        eprintln!("[rose-fsr] {msg}");
        if let Some(f) = &mut self.0 {
            let _ = writeln!(f, "{msg}");
        }
    }
}

/// Prepende `value` a uma variável no formato lista separada por ':'.
fn prepend_path_var(name: &str, value: &Path) {
    let mut parts = vec![value.as_os_str().to_owned()];
    if let Some(old) = env::var_os(name)
        && !old.is_empty()
    {
        parts.push(old);
    }
    let joined = parts.join(std::ffi::OsStr::new(":"));
    // SAFETY: processo single-thread neste ponto.
    unsafe { env::set_var(name, joined) };
}

fn append_list_var(name: &str, value: &str) {
    let new = match env::var(name) {
        Ok(old) if old.split(':').any(|v| v == value) => old,
        Ok(old) if !old.is_empty() => format!("{old}:{value}"),
        _ => value.to_owned(),
    };
    // SAFETY: processo single-thread neste ponto.
    unsafe { env::set_var(name, new) };
}

fn main() -> ExitCode {
    let mut log = Log::open();
    let args: Vec<OsString> = env::args_os().skip(1).collect();
    log.line(format!("args: {args:?}"));

    let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let game = env::var_os("ROSE_FSR_GAME")
        .map(PathBuf::from)
        .unwrap_or_else(|| cwd.join("trose"));
    let game = fs::canonicalize(&game).unwrap_or(game);
    if !game.is_file() {
        log.line(format!(
            "ERRO: jogo não encontrado em {} (cwd = {}). Use ROSE_FSR_GAME ou --exe-dir.",
            game.display(),
            cwd.display()
        ));
        return ExitCode::from(1);
    }

    let disabled = env::var("ROSE_FSR_DISABLE").is_ok_and(|v| v == "1");
    if disabled {
        log.line("ROSE_FSR_DISABLE=1: executando sem a camada");
    } else {
        let layer_dir = env::var_os("ROSE_FSR_LAYER_DIR")
            .map(PathBuf::from)
            .or_else(|| {
                env::current_exe()
                    .ok()
                    .and_then(|p| fs::canonicalize(p).ok())
                    .and_then(|p| p.parent().map(|d| d.join("layer")))
            })
            .unwrap_or_else(|| PathBuf::from("layer"));

        if layer_dir.join(LAYER_MANIFEST).is_file() {
            prepend_path_var("VK_ADD_LAYER_PATH", &layer_dir);
            append_list_var("VK_INSTANCE_LAYERS", LAYER_NAME);
            log.line(format!("camada: {} ({LAYER_NAME})", layer_dir.display()));
        } else {
            log.line(format!(
                "AVISO: manifesto não encontrado em {}; executando sem a camada",
                layer_dir.join(LAYER_MANIFEST).display()
            ));
        }
    }

    let workdir = game.parent().map(Path::to_path_buf).unwrap_or(cwd);
    log.line(format!(
        "exec {} (cwd {})",
        game.display(),
        workdir.display()
    ));
    drop(log);

    let err = Command::new(&game).args(&args).current_dir(&workdir).exec();
    let mut log = Log(OpenOptions::new()
        .append(true)
        .open(cache_dir().join("launcher.log"))
        .ok());
    log.line(format!("ERRO: exec falhou: {err}"));
    ExitCode::from(1)
}
