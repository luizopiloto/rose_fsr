//! Ícone da janela no Wayland.
//!
//! No X11 o ícone de `ViewportBuilder::with_icon` basta. No Wayland a janela
//! não tem ícone próprio: o compositor procura um `.desktop` com o mesmo
//! app id e, sem ele (o app é portátil, nada instalado), mostra um genérico.
//! O protocolo `xdg-toplevel-icon-v1` (KWin 6.1+, Mutter 47+, …) deixa o app
//! enviar os pixels. Isto usa a mesma conexão do winit (objetos numa fila
//! própria) e fica vivo enquanto a janela existir.

use std::os::fd::AsFd;

use raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
use wayland_client::backend::{Backend, ObjectId};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_registry::WlRegistry;
use wayland_client::protocol::wl_shm::{self, WlShm};
use wayland_client::protocol::wl_shm_pool::WlShmPool;
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, delegate_noop};
use wayland_protocols::xdg::shell::client::xdg_toplevel::XdgToplevel;
use wayland_protocols::xdg::toplevel_icon::v1::client::xdg_toplevel_icon_manager_v1::XdgToplevelIconManagerV1;
use wayland_protocols::xdg::toplevel_icon::v1::client::xdg_toplevel_icon_v1::XdgToplevelIconV1;
use winit::platform::wayland::WindowExtWayland;

/// Tamanhos enviados (o compositor escolhe o mais próximo do que desenha).
const SIZES: [u32; 4] = [32, 48, 64, 128];

pub struct State;

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: <WlRegistry as Proxy>::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
delegate_noop!(State: ignore WlShm);
delegate_noop!(State: ignore WlShmPool);
delegate_noop!(State: ignore WlBuffer);
delegate_noop!(State: ignore XdgToplevelIconManagerV1);
delegate_noop!(State: ignore XdgToplevelIconV1);

/// Mantém o ícone e os buffers vivos (o protocolo exige os buffers enquanto
/// o ícone existir).
pub struct WindowIcon {
    _conn: Connection,
    _queue: EventQueue<State>,
    _icon: XdgToplevelIconV1,
    _buffers: Vec<WlBuffer>,
}

/// Envia `png` (quadrado) como ícone da janela. None fora do Wayland ou se
/// o compositor não tiver o protocolo; aí fica o comportamento normal.
pub fn set(cc: &eframe::CreationContext, png: &[u8]) -> Option<WindowIcon> {
    let RawDisplayHandle::Wayland(display) = cc.display_handle().ok()?.as_raw() else {
        return None;
    };
    let toplevel_ptr = cc.winit_window()?.xdg_toplevel()?;
    // SAFETY: o wl_display é o do winit, vivo enquanto a janela existir (e o
    // WindowIcon fica no App, que morre antes dela). Conexão "estrangeira":
    // não é fechada ao soltar.
    let conn = Connection::from_backend(unsafe {
        Backend::from_foreign_display(display.display.as_ptr().cast())
    });
    let (globals, queue) = registry_queue_init::<State>(&conn).ok()?;
    let qh = queue.handle();
    let manager: XdgToplevelIconManagerV1 = globals.bind(&qh, 1..=1, ()).ok()?;
    let shm: WlShm = globals.bind(&qh, 1..=1, ()).ok()?;
    // SAFETY: o xdg_toplevel do winit vive tanto quanto a janela.
    let id = unsafe { ObjectId::from_ptr(XdgToplevel::interface(), toplevel_ptr.as_ptr().cast()) }
        .ok()?;
    let toplevel = XdgToplevel::from_id(&conn, id).ok()?;

    // Pixels em ARGB8888 (bytes B, G, R, A na memória), alfa pré-multiplicado.
    let src = image::load_from_memory(png).ok()?.into_rgba8();
    let mut data = Vec::new();
    for s in SIZES {
        let img = image::imageops::resize(&src, s, s, image::imageops::FilterType::Lanczos3);
        for p in img.pixels() {
            let [r, g, b, a] = p.0;
            let pm = |c: u8| ((c as u16 * a as u16 + 127) / 255) as u8;
            data.extend_from_slice(&[pm(b), pm(g), pm(r), a]);
        }
    }
    let file = shm_file(&data)?;
    let pool = shm.create_pool(file.as_fd(), data.len() as i32, &qh, ());
    let icon = manager.create_icon(&qh, ());
    let mut buffers = Vec::new();
    let mut offset = 0;
    for s in SIZES {
        let (s, stride) = (s as i32, s as i32 * 4);
        let buf = pool.create_buffer(offset, s, s, stride, wl_shm::Format::Argb8888, &qh, ());
        icon.add_buffer(&buf, 1);
        buffers.push(buf);
        offset += stride * s;
    }
    // Vale no próximo commit da superfície (o próximo quadro do egui).
    manager.set_icon(&toplevel, Some(&icon));
    pool.destroy();
    conn.flush().ok()?;
    cc.egui_ctx.request_repaint();
    Some(WindowIcon {
        _conn: conn,
        _queue: queue,
        _icon: icon,
        _buffers: buffers,
    })
}

/// Arquivo temporário (já apagado do disco) com os pixels, para o wl_shm.
fn shm_file(data: &[u8]) -> Option<std::fs::File> {
    use std::io::Write;
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let path = dir.join(format!("rose-fsr-gui-icon-{}", std::process::id()));
    let mut f = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)
        .ok()?;
    let _ = std::fs::remove_file(&path);
    f.write_all(data).ok()?;
    Some(f)
}
