//! Log simples em arquivo: $ROSE_FSR_LOG ou ~/.cache/rose-fsr/layer.log.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

struct Logger {
    file: Option<File>,
    start: Instant,
}

static LOGGER: OnceLock<Mutex<Logger>> = OnceLock::new();

fn path() -> PathBuf {
    if let Some(p) = std::env::var_os("ROSE_FSR_LOG") {
        return PathBuf::from(p);
    }
    // Testes nunca escrevem no log do jogo.
    if cfg!(test) {
        return std::env::temp_dir().join("rose-fsr-test.log");
    }
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("rose-fsr").join("layer.log")
}

fn logger() -> &'static Mutex<Logger> {
    LOGGER.get_or_init(|| {
        let p = path();
        if let Some(dir) = p.parent() {
            let _ = fs::create_dir_all(dir);
        }
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&p)
            .ok();
        Mutex::new(Logger {
            file,
            start: Instant::now(),
        })
    })
}

pub fn write(args: std::fmt::Arguments<'_>) {
    let Ok(mut l) = logger().lock() else { return };
    let t = l.start.elapsed().as_secs_f64();
    if let Some(f) = &mut l.file {
        let _ = writeln!(f, "[{t:9.3}] {args}");
    }
}

#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => { $crate::log::write(format_args!($($arg)*)) };
}
