//! Captura do quadro sem HUD (modo B).
//!
//! O jogo desenha a cena 3D numa imagem própria e, no último render pass,
//! copia essa imagem para o backbuffer (nosso proxy) e desenha a interface
//! por cima. Observando os comandos (sem alterar nenhum), descobrimos a cada
//! quadro qual imagem é a cena:
//!
//! > a última imagem 1x, com o tamanho da tela, escrita (resolve, cópia, blit
//! > ou anexo de cor) antes do primeiro render pass que desenha no proxy.
//!
//! e a profundidade da cena (anexo de profundidade do último render pass de
//! tela cheia antes disso). Os layouts são rastreados pelas barreiras e pelos
//! `finalLayout` dos render passes, na ordem dos submits.
//!
//! No `vkQueuePresentKHR` (fila do jogo), a camada copia a cena para uma
//! imagem dela; a ordem da fila garante que a cópia lê o quadro certo.
//!
//! Modo "cedo" (padrão): no ROSE os nomes, partículas e o
//! glow são desenhados no passe 3D, depois de um primeiro resolve para a mesma
//! imagem da cena. Logo após esse resolve, a camada grava (no command buffer do
//! jogo, fora de render pass) uma cópia da cena para uma imagem dela. O
//! resultado do jogo não muda; só ganhamos a cena sem nomes.
//!
//! `ROSE_FSR_HUDLESS=tarde` usa só a cena no fim do passe 3D;
//! `ROSE_FSR_HUDLESS=0` desliga.

use crate::state::{self, key};
use ash::vk::{self, Handle};
use std::collections::{HashMap, HashSet};
use std::ffi::CStr;
use std::mem::transmute;
use std::sync::{Mutex, MutexGuard, OnceLock};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Off,
    /// Cena no fim do passe 3D (com nomes, partículas e glow).
    Late,
    /// Cena no primeiro resolve (sem nomes, partículas e glow).
    Early,
}

pub fn mode() -> Mode {
    static E: OnceLock<Mode> = OnceLock::new();
    *E.get_or_init(|| {
        // O trace instala os mesmos hooks; um de cada vez.
        if crate::trace::target().is_some() {
            return Mode::Off;
        }
        match std::env::var("ROSE_FSR_HUDLESS").as_deref().map(str::trim) {
            Ok("0") => Mode::Off,
            Ok("tarde") | Ok("late") | Ok("1") => Mode::Late,
            _ => Mode::Early,
        }
    })
}

pub fn enabled() -> bool {
    mode() != Mode::Off
}

#[derive(Clone, Copy)]
struct ImgMeta {
    w: u32,
    h: u32,
    samples: vk::SampleCountFlags,
    format: vk::Format,
    depth: bool,
    usage: vk::ImageUsageFlags,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Found {
    pub scene: vk::Image,
    pub scene_layout: vk::ImageLayout,
    pub format: vk::Format,
    pub w: u32,
    pub h: u32,
    pub depth: Option<vk::Image>,
    pub depth_layout: vk::ImageLayout,
    /// Modo cedo: nossa cópia da cena do primeiro resolve (sem nomes,
    /// partículas e glow), em TRANSFER_SRC_OPTIMAL; mesmo formato da cena.
    pub early: Option<vk::Image>,
    /// Profundidade: formato, amostras e se pode ser lida num shader.
    pub depth_format: vk::Format,
    pub depth_samples: vk::SampleCountFlags,
    pub depth_sampled: bool,
}

enum Ev {
    /// Início de render pass: anexos (imagem, layout final) e tamanho.
    Pass {
        atts: Vec<(u64, vk::ImageLayout)>,
        w: u32,
        h: u32,
    },
    /// Escrita fora de render pass (resolve/cópia/blit): destino e layout.
    Write {
        img: u64,
        layout: vk::ImageLayout,
    },
    Barrier {
        img: u64,
        layout: vk::ImageLayout,
    },
    /// A camada copiou a cena (primeiro resolve) para a imagem `early`.
    Early,
}

/// Imagem própria com a cena do primeiro resolve (modo cedo).
#[derive(Clone, Copy)]
struct EarlyImg {
    image: vk::Image,
    mem: vk::DeviceMemory,
    w: u32,
    h: u32,
    /// Imagem do jogo de onde copiamos.
    src: u64,
}

#[derive(Default)]
struct St {
    images: HashMap<u64, ImgMeta>,
    views: HashMap<u64, u64>,
    fbs: HashMap<u64, Vec<u64>>,
    rps: HashMap<u64, Vec<vk::ImageLayout>>,
    proxies: HashSet<u64>,
    layouts: HashMap<u64, vk::ImageLayout>,
    cmds: HashMap<u64, Vec<Ev>>,
    found: Option<Found>,
    /// Pares (cena, profundidade) já registrados no log.
    logged: HashSet<(u64, Option<u64>)>,
    /// Imagem da cena principal no último quadro: alvo do primeiro resolve
    /// (o da cópia do modo cedo). Nem sempre é a cena final: em boa parte
    /// dos quadros o ROSE compõe nomes/partículas/brilho noutra imagem 1x.
    last_scene: Option<u64>,
    early: Option<EarlyImg>,
    early_done: HashSet<u64>,
    early_logged: bool,
    /// Views nossas da profundidade do jogo (imagem -> view), para o shader de cópia.
    depth_views: HashMap<u64, vk::ImageView>,
    /// Diagnóstico: estrutura dos quadros (sequência de passes/escritas).
    sig_ids: HashMap<u64, usize>,
    sigs: Vec<(String, u64)>,
    sig_frames: u64,
}

fn st() -> MutexGuard<'static, St> {
    static S: OnceLock<Mutex<St>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(St::default()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
pub(crate) fn test_set_scene(img: vk::Image, w: u32, h: u32, format: vk::Format) {
    let mut s = st();
    s.images.insert(
        img.as_raw(),
        ImgMeta {
            w,
            h,
            samples: vk::SampleCountFlags::TYPE_1,
            format,
            depth: false,
            usage: vk::ImageUsageFlags::empty(),
        },
    );
    s.last_scene = Some(img.as_raw());
}

#[cfg(test)]
pub(crate) fn test_early() -> Option<vk::Image> {
    st().early.map(|e| e.image)
}

pub fn mark_proxy(img: vk::Image) {
    if enabled() {
        st().proxies.insert(img.as_raw());
    }
}

pub fn unmark_proxy(img: vk::Image) {
    if enabled() {
        st().proxies.remove(&img.as_raw());
    }
}

/// Resultado da detecção no último submit que desenhou no proxy.
pub fn take() -> Option<Found> {
    if !enabled() {
        return None;
    }
    st().found.take()
}

fn is_depth(f: vk::Format) -> bool {
    matches!(
        f,
        vk::Format::D16_UNORM
            | vk::Format::X8_D24_UNORM_PACK32
            | vk::Format::D32_SFLOAT
            | vk::Format::D16_UNORM_S8_UINT
            | vk::Format::D24_UNORM_S8_UINT
            | vk::Format::D32_SFLOAT_S8_UINT
    )
}

/// Processa, na ordem de execução, os eventos de um command buffer submetido.
/// Resumo de um command buffer para o log: P<w>x<h>[#img...] = passe
/// (sufixos: d profundidade, m MSAA, x proxy), W#img = resolve/cópia/blit,
/// E = cópia cedo. Cada variação nova vai para o log (até 40).
fn signature(s: &mut St, evs: &[Ev], found: Option<u64>) {
    if !evs.iter().any(
        |e| matches!(e, Ev::Pass { atts, .. } if atts.iter().any(|(i, _)| s.proxies.contains(i))),
    ) {
        return;
    }
    let id = |s: &mut St, img: u64| {
        let n = s.sig_ids.len();
        *s.sig_ids.entry(img).or_insert(n)
    };
    let mut out = String::new();
    for ev in evs {
        match ev {
            Ev::Pass { atts, w, h } => {
                out.push_str(&format!("P{w}x{h}["));
                for (k, (img, _)) in atts.iter().enumerate() {
                    if k > 0 {
                        out.push(',');
                    }
                    let m = s.images.get(img).copied();
                    let proxy = s.proxies.contains(img);
                    if proxy {
                        out.push('x');
                    } else {
                        out.push_str(&format!("#{}", id(s, *img)));
                    }
                    if let Some(m) = m {
                        if m.depth {
                            out.push('d');
                        }
                        if m.samples != vk::SampleCountFlags::TYPE_1 {
                            out.push('m');
                        }
                    }
                }
                out.push_str("] ");
            }
            Ev::Write { img, .. } => {
                let k = id(s, *img);
                out.push_str(&format!("W#{k} "));
            }
            Ev::Early => out.push_str("E "),
            Ev::Barrier { .. } => {}
        }
    }
    match found {
        Some(f) => {
            let k = id(s, f);
            out.push_str(&format!("=> cena #{k}"));
        }
        None => out.push_str("=> sem cena"),
    }
    s.sig_frames += 1;
    let frame = s.sig_frames;
    if let Some(e) = s.sigs.iter_mut().find(|(x, _)| *x == out) {
        e.1 += 1;
    } else if s.sigs.len() < 40 {
        log!("estrutura #{} (quadro {frame}): {out}", s.sigs.len());
        s.sigs.push((out, 1));
    }
    if frame.is_multiple_of(40000) {
        let c: Vec<String> = s
            .sigs
            .iter()
            .enumerate()
            .map(|(k, (_, n))| format!("#{k}×{n}"))
            .collect();
        log!("estruturas até o quadro {frame}: {}", c.join(" "));
    }
}

fn process(s: &mut St, evs: &[Ev]) {
    let f = process_inner(s, evs);
    signature(s, evs, f);
}

fn process_inner(s: &mut St, evs: &[Ev]) -> Option<u64> {
    // Candidatos dentro deste command buffer (bgfx grava o quadro num só):
    // imagens 1x escritas, cada uma com a profundidade do passe que a gerou.
    let mut writes: Vec<(u64, Option<u64>)> = Vec::new();
    // As mesmas, na ordem da primeira escrita.
    let mut first: Vec<(u64, Option<u64>)> = Vec::new();
    let mut last_depth: Option<u64> = None;
    // (cena final, profundidade, cena principal)
    let mut found: Option<(u64, Option<u64>, u64)> = None;
    let mut early = false;
    for ev in evs {
        match *ev {
            Ev::Pass { ref atts, w, h } => {
                let proxy = atts.iter().any(|(i, _)| s.proxies.contains(i));
                if proxy {
                    if found.is_none() {
                        // Imagens do tamanho do passe do proxy. A cena final é
                        // a última escrita antes dele: no ROSE, ou o segundo
                        // resolve na cena principal, ou um passe 1x noutra
                        // imagem (nomes, partículas, brilho) com profundidade
                        // própria vazia. A cena principal (primeiro resolve,
                        // modo cedo) e a profundidade de verdade vêm da
                        // primeira imagem escrita por um passe com profundidade.
                        let full = |&&(img, _): &&(u64, Option<u64>)| {
                            s.images.get(&img).is_some_and(|m| m.w == w && m.h == h)
                        };
                        let same = |d: &u64| s.images.get(d).is_some_and(|m| m.w == w && m.h == h);
                        if let Some(&(sc, sc_depth)) = writes.iter().rev().find(full) {
                            let (main, depth) = first
                                .iter()
                                .filter(full)
                                .find(|(_, d)| d.is_some_and(|d| same(&d)))
                                .map_or((sc, sc_depth), |&(m, d)| (m, d));
                            found = Some((sc, depth.filter(same), main));
                        }
                    }
                } else {
                    let pass_depth = atts
                        .iter()
                        .find(|(i, _)| s.images.get(i).is_some_and(|m| m.depth))
                        .map(|x| x.0);
                    if pass_depth.is_some() {
                        last_depth = pass_depth;
                    }
                    for &(img, _) in atts {
                        if s.images
                            .get(&img)
                            .is_some_and(|m| !m.depth && m.samples == vk::SampleCountFlags::TYPE_1)
                        {
                            writes.retain(|w| w.0 != img);
                            writes.push((img, pass_depth));
                            if !first.iter().any(|w| w.0 == img) {
                                first.push((img, pass_depth));
                            }
                        }
                    }
                }
                for &(img, fin) in atts {
                    if fin != vk::ImageLayout::UNDEFINED {
                        s.layouts.insert(img, fin);
                    }
                }
            }
            Ev::Write { img, layout } => {
                if s.images
                    .get(&img)
                    .is_some_and(|m| !m.depth && m.samples == vk::SampleCountFlags::TYPE_1)
                {
                    writes.retain(|w| w.0 != img);
                    writes.push((img, last_depth));
                    if !first.iter().any(|w| w.0 == img) {
                        first.push((img, last_depth));
                    }
                }
                s.layouts.insert(img, layout);
            }
            Ev::Barrier { img, layout } => {
                s.layouts.insert(img, layout);
            }
            Ev::Early => early |= found.is_none(),
        }
    }
    if let Some((sc, depth, main)) = found {
        s.last_scene = Some(main);
        let m = s.images[&sc];
        let dm0 = depth.and_then(|d| s.images.get(&d).copied());
        let mut f = Found {
            scene: vk::Image::from_raw(sc),
            scene_layout: s
                .layouts
                .get(&sc)
                .copied()
                .unwrap_or(vk::ImageLayout::UNDEFINED),
            format: m.format,
            w: m.w,
            h: m.h,
            depth: depth.map(vk::Image::from_raw),
            depth_layout: depth
                .and_then(|d| s.layouts.get(&d).copied())
                .unwrap_or(vk::ImageLayout::UNDEFINED),
            early: None,
            depth_format: dm0.map_or(vk::Format::UNDEFINED, |m| m.format),
            depth_samples: dm0.map_or(vk::SampleCountFlags::TYPE_1, |m| m.samples),
            depth_sampled: dm0.is_some_and(|m| m.usage.contains(vk::ImageUsageFlags::SAMPLED)),
        };
        if s.logged.len() < 8 && s.logged.insert((sc, depth)) {
            let dm = depth.and_then(|d| s.images.get(&d).copied());
            log!(
                "hudless: cena = {sc:#x} {:?} {}x{} (layout no fim do quadro {:?}); profundidade = {}",
                m.format,
                m.w,
                m.h,
                f.scene_layout,
                match (depth, dm) {
                    (Some(d), Some(dm)) => format!(
                        "{d:#x} {:?} {}x{} {:?} (layout {:?})",
                        dm.format, dm.w, dm.h, dm.samples, f.depth_layout
                    ),
                    _ => "não encontrada".into(),
                }
            );
        }
        if early
            && let Some(e) = s
                .early
                .filter(|e| e.src == main && e.w == m.w && e.h == m.h)
        {
            f.early = Some(e.image);
            if !s.early_logged {
                s.early_logged = true;
                log!(
                    "hudless (cedo): cópia do primeiro resolve da cena (sem nomes/partículas/glow) disponível"
                );
            }
        }
        s.found = Some(f);
    }
    found.map(|f| f.0)
}

unsafe fn on_submit(cmds: &[vk::CommandBuffer]) {
    let mut s = st();
    for c in cmds {
        if let Some(evs) = s.cmds.remove(&c.as_raw()) {
            process(&mut s, &evs);
        }
    }
}

fn push(cmd: vk::CommandBuffer, ev: Ev) {
    st().cmds.entry(cmd.as_raw()).or_default().push(ev);
}

// --- Hooks -----------------------------------------------------------------

macro_rules! dev {
    ($h:expr) => {
        match state::device(key($h)) {
            Some(d) => d,
            None => return Default::default(),
        }
    };
}

macro_rules! dev_unit {
    ($h:expr) => {
        match state::device(key($h)) {
            Some(d) => d,
            None => return,
        }
    };
}

unsafe fn next_fn(cell: &OnceLock<usize>, d: &state::DeviceData, name: &CStr) -> usize {
    *cell.get_or_init(|| (d.next_gdpa)(d.handle, name.as_ptr()).map_or(0, |f| f as usize))
}

unsafe extern "system" fn create_image(
    device: vk::Device,
    ci: *const vk::ImageCreateInfo<'_>,
    a: *const vk::AllocationCallbacks<'_>,
    out: *mut vk::Image,
) -> vk::Result {
    let d = dev!(device);
    let r = (d.fns.fp_v1_0().create_image)(device, ci, a, out);
    if r == vk::Result::SUCCESS {
        let c = &*ci;
        st().images.insert(
            (*out).as_raw(),
            ImgMeta {
                w: c.extent.width,
                h: c.extent.height,
                samples: c.samples,
                format: c.format,
                depth: is_depth(c.format),
                usage: c.usage,
            },
        );
    }
    r
}

unsafe extern "system" fn destroy_image(
    device: vk::Device,
    img: vk::Image,
    a: *const vk::AllocationCallbacks<'_>,
) {
    let d = dev_unit!(device);
    {
        let mut s = st();
        s.images.remove(&img.as_raw());
        s.layouts.remove(&img.as_raw());
        if s.found
            .is_some_and(|f| f.scene == img || f.depth == Some(img))
        {
            s.found = None;
        }
        if s.last_scene == Some(img.as_raw()) {
            s.last_scene = None;
        }
        // A cópia da cena só é lida na fila do jogo, depois dos quadros que já
        // terminaram (o jogo espera a GPU antes de destruir a imagem dele).
        if let Some(v) = s.depth_views.remove(&img.as_raw()) {
            d.fns.destroy_image_view(v, None);
        }
        if let Some(e) = s.early.take_if(|e| e.src == img.as_raw()) {
            d.fns.destroy_image(e.image, None);
            d.fns.free_memory(e.mem, None);
        }
    }
    (d.fns.fp_v1_0().destroy_image)(device, img, a)
}

unsafe extern "system" fn create_image_view(
    device: vk::Device,
    ci: *const vk::ImageViewCreateInfo<'_>,
    a: *const vk::AllocationCallbacks<'_>,
    out: *mut vk::ImageView,
) -> vk::Result {
    let d = dev!(device);
    let r = (d.fns.fp_v1_0().create_image_view)(device, ci, a, out);
    if r == vk::Result::SUCCESS {
        st().views.insert((*out).as_raw(), (*ci).image.as_raw());
    }
    r
}

unsafe extern "system" fn destroy_image_view(
    device: vk::Device,
    v: vk::ImageView,
    a: *const vk::AllocationCallbacks<'_>,
) {
    let d = dev_unit!(device);
    st().views.remove(&v.as_raw());
    (d.fns.fp_v1_0().destroy_image_view)(device, v, a)
}

unsafe extern "system" fn create_framebuffer(
    device: vk::Device,
    ci: *const vk::FramebufferCreateInfo<'_>,
    a: *const vk::AllocationCallbacks<'_>,
    out: *mut vk::Framebuffer,
) -> vk::Result {
    let d = dev!(device);
    let r = (d.fns.fp_v1_0().create_framebuffer)(device, ci, a, out);
    if r == vk::Result::SUCCESS {
        let c = &*ci;
        let views = if c.p_attachments.is_null()
            || c.flags.contains(vk::FramebufferCreateFlags::IMAGELESS)
        {
            Vec::new()
        } else {
            std::slice::from_raw_parts(c.p_attachments, c.attachment_count as usize)
                .iter()
                .map(|v| v.as_raw())
                .collect()
        };
        st().fbs.insert((*out).as_raw(), views);
    }
    r
}

unsafe extern "system" fn destroy_framebuffer(
    device: vk::Device,
    fb: vk::Framebuffer,
    a: *const vk::AllocationCallbacks<'_>,
) {
    let d = dev_unit!(device);
    st().fbs.remove(&fb.as_raw());
    (d.fns.fp_v1_0().destroy_framebuffer)(device, fb, a)
}

unsafe extern "system" fn create_render_pass(
    device: vk::Device,
    ci: *const vk::RenderPassCreateInfo<'_>,
    a: *const vk::AllocationCallbacks<'_>,
    out: *mut vk::RenderPass,
) -> vk::Result {
    let d = dev!(device);
    let r = (d.fns.fp_v1_0().create_render_pass)(device, ci, a, out);
    if r == vk::Result::SUCCESS {
        let c = &*ci;
        let fin = if c.p_attachments.is_null() {
            Vec::new()
        } else {
            std::slice::from_raw_parts(c.p_attachments, c.attachment_count as usize)
                .iter()
                .map(|x| x.final_layout)
                .collect()
        };
        st().rps.insert((*out).as_raw(), fin);
    }
    r
}

static NEXT_RP2: OnceLock<usize> = OnceLock::new();
static NEXT_RP2_KHR: OnceLock<usize> = OnceLock::new();

unsafe fn rp2(
    cell: &OnceLock<usize>,
    name: &CStr,
    device: vk::Device,
    ci: *const vk::RenderPassCreateInfo2<'_>,
    a: *const vk::AllocationCallbacks<'_>,
    out: *mut vk::RenderPass,
) -> vk::Result {
    let d = dev!(device);
    let f = next_fn(cell, &d, name);
    if f == 0 {
        return vk::Result::ERROR_EXTENSION_NOT_PRESENT;
    }
    let f: vk::PFN_vkCreateRenderPass2 = transmute(f);
    let r = f(device, ci, a, out);
    if r == vk::Result::SUCCESS {
        let c = &*ci;
        let fin = if c.p_attachments.is_null() {
            Vec::new()
        } else {
            std::slice::from_raw_parts(c.p_attachments, c.attachment_count as usize)
                .iter()
                .map(|x| x.final_layout)
                .collect()
        };
        st().rps.insert((*out).as_raw(), fin);
    }
    r
}

unsafe extern "system" fn create_render_pass2(
    device: vk::Device,
    ci: *const vk::RenderPassCreateInfo2<'_>,
    a: *const vk::AllocationCallbacks<'_>,
    out: *mut vk::RenderPass,
) -> vk::Result {
    rp2(&NEXT_RP2, c"vkCreateRenderPass2", device, ci, a, out)
}

unsafe extern "system" fn create_render_pass2_khr(
    device: vk::Device,
    ci: *const vk::RenderPassCreateInfo2<'_>,
    a: *const vk::AllocationCallbacks<'_>,
    out: *mut vk::RenderPass,
) -> vk::Result {
    rp2(&NEXT_RP2_KHR, c"vkCreateRenderPass2KHR", device, ci, a, out)
}

unsafe extern "system" fn begin_command_buffer(
    cmd: vk::CommandBuffer,
    bi: *const vk::CommandBufferBeginInfo<'_>,
) -> vk::Result {
    let d = dev!(cmd);
    {
        let mut s = st();
        s.cmds.remove(&cmd.as_raw());
        s.early_done.remove(&cmd.as_raw());
    }
    (d.fns.fp_v1_0().begin_command_buffer)(cmd, bi)
}

unsafe fn on_begin_pass(cmd: vk::CommandBuffer, bi: &vk::RenderPassBeginInfo<'_>) {
    let mut s = st();
    let mut views: Vec<u64> = s
        .fbs
        .get(&bi.framebuffer.as_raw())
        .cloned()
        .unwrap_or_default();
    let mut p = bi.p_next as *const vk::BaseInStructure<'_>;
    while !p.is_null() {
        if (*p).s_type == vk::StructureType::RENDER_PASS_ATTACHMENT_BEGIN_INFO {
            let ab = &*(p as *const vk::RenderPassAttachmentBeginInfo<'_>);
            views = std::slice::from_raw_parts(ab.p_attachments, ab.attachment_count as usize)
                .iter()
                .map(|v| v.as_raw())
                .collect();
        }
        p = (*p).p_next;
    }
    let fins = s
        .rps
        .get(&bi.render_pass.as_raw())
        .cloned()
        .unwrap_or_default();
    let atts: Vec<(u64, vk::ImageLayout)> = views
        .iter()
        .enumerate()
        .filter_map(|(k, v)| {
            let img = *s.views.get(v)?;
            Some((
                img,
                fins.get(k).copied().unwrap_or(vk::ImageLayout::UNDEFINED),
            ))
        })
        .collect();
    let ev = Ev::Pass {
        atts,
        w: bi.render_area.extent.width,
        h: bi.render_area.extent.height,
    };
    s.cmds.entry(cmd.as_raw()).or_default().push(ev);
}

unsafe extern "system" fn cmd_begin_render_pass(
    cmd: vk::CommandBuffer,
    bi: *const vk::RenderPassBeginInfo<'_>,
    contents: vk::SubpassContents,
) {
    let d = dev_unit!(cmd);
    on_begin_pass(cmd, &*bi);
    (d.fns.fp_v1_0().cmd_begin_render_pass)(cmd, bi, contents)
}

static NEXT_BRP2: OnceLock<usize> = OnceLock::new();
static NEXT_BRP2_KHR: OnceLock<usize> = OnceLock::new();

unsafe fn brp2(
    cell: &OnceLock<usize>,
    name: &CStr,
    cmd: vk::CommandBuffer,
    bi: *const vk::RenderPassBeginInfo<'_>,
    si: *const vk::SubpassBeginInfo<'_>,
) {
    let d = dev_unit!(cmd);
    on_begin_pass(cmd, &*bi);
    let f = next_fn(cell, &d, name);
    if f != 0 {
        let f: vk::PFN_vkCmdBeginRenderPass2 = transmute(f);
        f(cmd, bi, si);
    }
}

unsafe extern "system" fn cmd_begin_render_pass2(
    cmd: vk::CommandBuffer,
    bi: *const vk::RenderPassBeginInfo<'_>,
    si: *const vk::SubpassBeginInfo<'_>,
) {
    brp2(&NEXT_BRP2, c"vkCmdBeginRenderPass2", cmd, bi, si)
}

unsafe extern "system" fn cmd_begin_render_pass2_khr(
    cmd: vk::CommandBuffer,
    bi: *const vk::RenderPassBeginInfo<'_>,
    si: *const vk::SubpassBeginInfo<'_>,
) {
    brp2(&NEXT_BRP2_KHR, c"vkCmdBeginRenderPass2KHR", cmd, bi, si)
}

#[allow(clippy::too_many_arguments)]
unsafe extern "system" fn cmd_pipeline_barrier(
    cmd: vk::CommandBuffer,
    ss: vk::PipelineStageFlags,
    ds: vk::PipelineStageFlags,
    df: vk::DependencyFlags,
    nm: u32,
    m: *const vk::MemoryBarrier<'_>,
    nb: u32,
    b: *const vk::BufferMemoryBarrier<'_>,
    ni: u32,
    ib: *const vk::ImageMemoryBarrier<'_>,
) {
    let d = dev_unit!(cmd);
    if ni > 0 && !ib.is_null() {
        let mut s = st();
        let list = s.cmds.entry(cmd.as_raw()).or_default();
        for x in std::slice::from_raw_parts(ib, ni as usize) {
            list.push(Ev::Barrier {
                img: x.image.as_raw(),
                layout: x.new_layout,
            });
        }
    }
    (d.fns.fp_v1_0().cmd_pipeline_barrier)(cmd, ss, ds, df, nm, m, nb, b, ni, ib)
}

static NEXT_PB2: OnceLock<usize> = OnceLock::new();
static NEXT_PB2_KHR: OnceLock<usize> = OnceLock::new();

unsafe fn pb2(
    cell: &OnceLock<usize>,
    name: &CStr,
    cmd: vk::CommandBuffer,
    di: *const vk::DependencyInfo<'_>,
) {
    let d = dev_unit!(cmd);
    let dep = &*di;
    if dep.image_memory_barrier_count > 0 && !dep.p_image_memory_barriers.is_null() {
        let mut s = st();
        let list = s.cmds.entry(cmd.as_raw()).or_default();
        for x in std::slice::from_raw_parts(
            dep.p_image_memory_barriers,
            dep.image_memory_barrier_count as usize,
        ) {
            list.push(Ev::Barrier {
                img: x.image.as_raw(),
                layout: x.new_layout,
            });
        }
    }
    let f = next_fn(cell, &d, name);
    if f != 0 {
        let f: vk::PFN_vkCmdPipelineBarrier2 = transmute(f);
        f(cmd, di);
    }
}

unsafe extern "system" fn cmd_pipeline_barrier2(
    cmd: vk::CommandBuffer,
    di: *const vk::DependencyInfo<'_>,
) {
    pb2(&NEXT_PB2, c"vkCmdPipelineBarrier2", cmd, di)
}

unsafe extern "system" fn cmd_pipeline_barrier2_khr(
    cmd: vk::CommandBuffer,
    di: *const vk::DependencyInfo<'_>,
) {
    pb2(&NEXT_PB2_KHR, c"vkCmdPipelineBarrier2KHR", cmd, di)
}

unsafe extern "system" fn cmd_resolve_image(
    cmd: vk::CommandBuffer,
    src: vk::Image,
    sl: vk::ImageLayout,
    dst: vk::Image,
    dl: vk::ImageLayout,
    n: u32,
    r: *const vk::ImageResolve,
) {
    let d = dev_unit!(cmd);
    push(
        cmd,
        Ev::Write {
            img: dst.as_raw(),
            layout: dl,
        },
    );
    (d.fns.fp_v1_0().cmd_resolve_image)(cmd, src, sl, dst, dl, n, r);
    if mode() == Mode::Early {
        early_copy(&d, cmd, dst, dl);
    }
}

/// Logo depois do primeiro resolve para a cena num command buffer, copia a
/// cena para a nossa imagem (o conteúdo e o layout da imagem do jogo ficam
/// como estavam).
pub(crate) unsafe fn early_copy(
    d: &state::DeviceData,
    cmd: vk::CommandBuffer,
    dst: vk::Image,
    dl: vk::ImageLayout,
) {
    let mut s = st();
    if s.last_scene != Some(dst.as_raw()) || !s.early_done.insert(cmd.as_raw()) {
        return;
    }
    let Some(m) = s.images.get(&dst.as_raw()).copied() else {
        return;
    };
    if s.early
        .is_some_and(|e| e.src != dst.as_raw() || e.w != m.w || e.h != m.h)
    {
        // Cena nova (redimensionou): a imagem antiga pode estar em uso na GPU.
        // Só acontece em troca de resolução; espera a GPU antes de trocar.
        let e = s.early.take().expect("conferido");
        let _ = d.wait_idle();
        d.fns.destroy_image(e.image, None);
        d.fns.free_memory(e.mem, None);
    }
    if s.early.is_none() {
        match create_early(d, m, dst.as_raw()) {
            Ok(e) => s.early = Some(e),
            Err(err) => {
                log!("hudless (cedo): falha ao criar imagem: {err:?}");
                return;
            }
        }
    }
    let e = s.early.expect("criada acima");
    s.cmds.entry(cmd.as_raw()).or_default().push(Ev::Early);
    drop(s);
    let dev = &d.fns;
    let range = crate::common::color_range(1);
    let bar = |img, a0, a1, l0, l1| {
        vk::ImageMemoryBarrier::default()
            .src_access_mask(a0)
            .dst_access_mask(a1)
            .old_layout(l0)
            .new_layout(l1)
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .image(img)
            .subresource_range(range)
    };
    let tw = vk::AccessFlags::TRANSFER_WRITE;
    let tr = vk::AccessFlags::TRANSFER_READ;
    let src_l = vk::ImageLayout::TRANSFER_SRC_OPTIMAL;
    let mut pre = vec![bar(
        e.image,
        tr,
        tw,
        vk::ImageLayout::UNDEFINED,
        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
    )];
    if dl != src_l && dl != vk::ImageLayout::GENERAL {
        pre.push(bar(dst, tw, tr, dl, src_l));
    }
    let mb = [vk::MemoryBarrier::default()
        .src_access_mask(tw)
        .dst_access_mask(tr | tw)];
    dev.cmd_pipeline_barrier(
        cmd,
        vk::PipelineStageFlags::TRANSFER | vk::PipelineStageFlags::ALL_COMMANDS,
        vk::PipelineStageFlags::TRANSFER,
        vk::DependencyFlags::empty(),
        &mb,
        &[],
        &pre,
    );
    let sub = vk::ImageSubresourceLayers {
        aspect_mask: vk::ImageAspectFlags::COLOR,
        mip_level: 0,
        base_array_layer: 0,
        layer_count: 1,
    };
    let read_l = if dl == vk::ImageLayout::GENERAL {
        dl
    } else {
        src_l
    };
    dev.cmd_copy_image(
        cmd,
        dst,
        read_l,
        e.image,
        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
        &[vk::ImageCopy {
            src_subresource: sub,
            dst_subresource: sub,
            extent: vk::Extent3D {
                width: m.w,
                height: m.h,
                depth: 1,
            },
            ..Default::default()
        }],
    );
    let mut post = vec![bar(
        e.image,
        tw,
        tr,
        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
        src_l,
    )];
    if read_l != dl {
        post.push(bar(
            dst,
            tr,
            tw | vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE,
            src_l,
            dl,
        ));
    }
    dev.cmd_pipeline_barrier(
        cmd,
        vk::PipelineStageFlags::TRANSFER,
        vk::PipelineStageFlags::ALL_COMMANDS,
        vk::DependencyFlags::empty(),
        &[],
        &[],
        &post,
    );
}

unsafe fn create_early(
    d: &state::DeviceData,
    m: ImgMeta,
    src: u64,
) -> Result<EarlyImg, vk::Result> {
    let dev = &d.fns;
    let mut fams = d.game_families.clone();
    fams.sort_unstable();
    fams.dedup();
    let mut ci = vk::ImageCreateInfo::default()
        .image_type(vk::ImageType::TYPE_2D)
        .format(m.format)
        .extent(vk::Extent3D {
            width: m.w,
            height: m.h,
            depth: 1,
        })
        .mip_levels(1)
        .array_layers(1)
        .samples(vk::SampleCountFlags::TYPE_1)
        .tiling(vk::ImageTiling::OPTIMAL)
        .usage(vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::TRANSFER_SRC)
        .initial_layout(vk::ImageLayout::UNDEFINED);
    ci = if fams.len() > 1 {
        ci.sharing_mode(vk::SharingMode::CONCURRENT)
            .queue_family_indices(&fams)
    } else {
        ci.sharing_mode(vk::SharingMode::EXCLUSIVE)
    };
    // Direto no próximo da cadeia: não passa pelo nosso hook de vkCreateImage.
    let image = dev.create_image(&ci, None)?;
    let req = dev.get_image_memory_requirements(image);
    let Some(mt) = d.memory_type(req.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL)
    else {
        dev.destroy_image(image, None);
        return Err(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY);
    };
    let mem = match dev.allocate_memory(
        &vk::MemoryAllocateInfo::default()
            .allocation_size(req.size)
            .memory_type_index(mt),
        None,
    ) {
        Ok(x) => x,
        Err(e) => {
            dev.destroy_image(image, None);
            return Err(e);
        }
    };
    if let Err(e) = dev.bind_image_memory(image, mem, 0) {
        dev.destroy_image(image, None);
        dev.free_memory(mem, None);
        return Err(e);
    }
    Ok(EarlyImg {
        image,
        mem,
        w: m.w,
        h: m.h,
        src,
    })
}

#[allow(clippy::too_many_arguments)]
unsafe extern "system" fn cmd_blit_image(
    cmd: vk::CommandBuffer,
    src: vk::Image,
    sl: vk::ImageLayout,
    dst: vk::Image,
    dl: vk::ImageLayout,
    n: u32,
    r: *const vk::ImageBlit,
    f: vk::Filter,
) {
    let d = dev_unit!(cmd);
    push(
        cmd,
        Ev::Write {
            img: dst.as_raw(),
            layout: dl,
        },
    );
    (d.fns.fp_v1_0().cmd_blit_image)(cmd, src, sl, dst, dl, n, r, f)
}

unsafe extern "system" fn cmd_copy_image(
    cmd: vk::CommandBuffer,
    src: vk::Image,
    sl: vk::ImageLayout,
    dst: vk::Image,
    dl: vk::ImageLayout,
    n: u32,
    r: *const vk::ImageCopy,
) {
    let d = dev_unit!(cmd);
    push(
        cmd,
        Ev::Write {
            img: dst.as_raw(),
            layout: dl,
        },
    );
    (d.fns.fp_v1_0().cmd_copy_image)(cmd, src, sl, dst, dl, n, r)
}

unsafe extern "system" fn queue_submit(
    queue: vk::Queue,
    n: u32,
    submits: *const vk::SubmitInfo<'_>,
    fence: vk::Fence,
) -> vk::Result {
    let d = dev!(queue);
    for k in 0..n as usize {
        let si = &*submits.add(k);
        if si.command_buffer_count > 0 && !si.p_command_buffers.is_null() {
            on_submit(std::slice::from_raw_parts(
                si.p_command_buffers,
                si.command_buffer_count as usize,
            ));
        }
    }
    (d.fns.fp_v1_0().queue_submit)(queue, n, submits, fence)
}

static NEXT_S2: OnceLock<usize> = OnceLock::new();
static NEXT_S2_KHR: OnceLock<usize> = OnceLock::new();

unsafe fn submit2(
    cell: &OnceLock<usize>,
    name: &CStr,
    queue: vk::Queue,
    n: u32,
    submits: *const vk::SubmitInfo2<'_>,
    fence: vk::Fence,
) -> vk::Result {
    let d = dev!(queue);
    for k in 0..n as usize {
        let si = &*submits.add(k);
        if si.command_buffer_info_count > 0 && !si.p_command_buffer_infos.is_null() {
            let cmds: Vec<vk::CommandBuffer> = std::slice::from_raw_parts(
                si.p_command_buffer_infos,
                si.command_buffer_info_count as usize,
            )
            .iter()
            .map(|i| i.command_buffer)
            .collect();
            on_submit(&cmds);
        }
    }
    let f = next_fn(cell, &d, name);
    if f == 0 {
        return vk::Result::ERROR_EXTENSION_NOT_PRESENT;
    }
    let f: vk::PFN_vkQueueSubmit2 = transmute(f);
    f(queue, n, submits, fence)
}

unsafe extern "system" fn queue_submit2(
    queue: vk::Queue,
    n: u32,
    s: *const vk::SubmitInfo2<'_>,
    f: vk::Fence,
) -> vk::Result {
    submit2(&NEXT_S2, c"vkQueueSubmit2", queue, n, s, f)
}

unsafe extern "system" fn queue_submit2_khr(
    queue: vk::Queue,
    n: u32,
    s: *const vk::SubmitInfo2<'_>,
    f: vk::Fence,
) -> vk::Result {
    submit2(&NEXT_S2_KHR, c"vkQueueSubmit2KHR", queue, n, s, f)
}

macro_rules! pfn {
    ($f:expr, $t:ty) => {
        Some(transmute::<*const (), unsafe extern "system" fn()>(
            $f as $t as *const (),
        ))
    };
}

pub unsafe fn hook(name: &CStr) -> vk::PFN_vkVoidFunction {
    if !enabled() {
        return None;
    }
    match name.to_bytes() {
        b"vkCreateImage" => pfn!(create_image, vk::PFN_vkCreateImage),
        b"vkDestroyImage" => pfn!(destroy_image, vk::PFN_vkDestroyImage),
        b"vkCreateImageView" => pfn!(create_image_view, vk::PFN_vkCreateImageView),
        b"vkDestroyImageView" => pfn!(destroy_image_view, vk::PFN_vkDestroyImageView),
        b"vkCreateFramebuffer" => pfn!(create_framebuffer, vk::PFN_vkCreateFramebuffer),
        b"vkDestroyFramebuffer" => pfn!(destroy_framebuffer, vk::PFN_vkDestroyFramebuffer),
        b"vkCreateRenderPass" => pfn!(create_render_pass, vk::PFN_vkCreateRenderPass),
        b"vkCreateRenderPass2" => pfn!(create_render_pass2, vk::PFN_vkCreateRenderPass2),
        b"vkCreateRenderPass2KHR" => pfn!(create_render_pass2_khr, vk::PFN_vkCreateRenderPass2),
        b"vkBeginCommandBuffer" => pfn!(begin_command_buffer, vk::PFN_vkBeginCommandBuffer),
        b"vkCmdBeginRenderPass" => pfn!(cmd_begin_render_pass, vk::PFN_vkCmdBeginRenderPass),
        b"vkCmdBeginRenderPass2" => pfn!(cmd_begin_render_pass2, vk::PFN_vkCmdBeginRenderPass2),
        b"vkCmdBeginRenderPass2KHR" => {
            pfn!(cmd_begin_render_pass2_khr, vk::PFN_vkCmdBeginRenderPass2)
        }
        b"vkCmdPipelineBarrier" => pfn!(cmd_pipeline_barrier, vk::PFN_vkCmdPipelineBarrier),
        b"vkCmdPipelineBarrier2" => pfn!(cmd_pipeline_barrier2, vk::PFN_vkCmdPipelineBarrier2),
        b"vkCmdPipelineBarrier2KHR" => {
            pfn!(cmd_pipeline_barrier2_khr, vk::PFN_vkCmdPipelineBarrier2)
        }
        b"vkCmdResolveImage" => pfn!(cmd_resolve_image, vk::PFN_vkCmdResolveImage),
        b"vkCmdBlitImage" => pfn!(cmd_blit_image, vk::PFN_vkCmdBlitImage),
        b"vkCmdCopyImage" => pfn!(cmd_copy_image, vk::PFN_vkCmdCopyImage),
        b"vkQueueSubmit" => pfn!(queue_submit, vk::PFN_vkQueueSubmit),
        b"vkQueueSubmit2" => pfn!(queue_submit2, vk::PFN_vkQueueSubmit2),
        b"vkQueueSubmit2KHR" => pfn!(queue_submit2_khr, vk::PFN_vkQueueSubmit2),
        _ => None,
    }
}

/// Grava, num command buffer da fila do jogo, a cópia da cena para `dst`
/// (imagem nossa, mesmo tamanho; formato pode diferir: usa blit). Deixa `dst`
/// em PRESENT_SRC_KHR, como um proxy, e devolve a cena ao layout original.
pub unsafe fn record_scene_copy(
    dev: &ash::Device,
    cmd: vk::CommandBuffer,
    f: &Found,
    dst: vk::Image,
    dst_format: vk::Format,
) {
    let range = crate::common::color_range(1);
    let mut pre = Vec::new();
    if f.scene_layout != vk::ImageLayout::TRANSFER_SRC_OPTIMAL {
        pre.push(
            vk::ImageMemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::MEMORY_WRITE)
                .dst_access_mask(vk::AccessFlags::TRANSFER_READ)
                .old_layout(f.scene_layout)
                .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .image(f.scene)
                .subresource_range(range),
        );
    }
    pre.push(
        vk::ImageMemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::empty())
            .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
            .old_layout(vk::ImageLayout::UNDEFINED)
            .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .image(dst)
            .subresource_range(range),
    );
    let mb = [vk::MemoryBarrier::default()
        .src_access_mask(vk::AccessFlags::MEMORY_WRITE)
        .dst_access_mask(vk::AccessFlags::TRANSFER_READ)];
    dev.cmd_pipeline_barrier(
        cmd,
        vk::PipelineStageFlags::ALL_COMMANDS,
        vk::PipelineStageFlags::TRANSFER,
        vk::DependencyFlags::empty(),
        &mb,
        &[],
        &pre,
    );
    let sub = vk::ImageSubresourceLayers {
        aspect_mask: vk::ImageAspectFlags::COLOR,
        mip_level: 0,
        base_array_layer: 0,
        layer_count: 1,
    };
    if f.format == dst_format {
        dev.cmd_copy_image(
            cmd,
            f.scene,
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            dst,
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            &[vk::ImageCopy {
                src_subresource: sub,
                dst_subresource: sub,
                extent: vk::Extent3D {
                    width: f.w,
                    height: f.h,
                    depth: 1,
                },
                ..Default::default()
            }],
        );
    } else {
        let corner = vk::Offset3D {
            x: f.w as i32,
            y: f.h as i32,
            z: 1,
        };
        dev.cmd_blit_image(
            cmd,
            f.scene,
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            dst,
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            &[vk::ImageBlit {
                src_subresource: sub,
                src_offsets: [vk::Offset3D::default(), corner],
                dst_subresource: sub,
                dst_offsets: [vk::Offset3D::default(), corner],
            }],
            vk::Filter::NEAREST,
        );
    }
    let mut post = vec![
        vk::ImageMemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
            .dst_access_mask(vk::AccessFlags::MEMORY_READ)
            .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
            .new_layout(vk::ImageLayout::PRESENT_SRC_KHR)
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .image(dst)
            .subresource_range(range),
    ];
    if f.scene_layout != vk::ImageLayout::TRANSFER_SRC_OPTIMAL {
        post.push(
            vk::ImageMemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::TRANSFER_READ)
                .dst_access_mask(vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE)
                .old_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                .new_layout(f.scene_layout)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .image(f.scene)
                .subresource_range(range),
        );
    }
    dev.cmd_pipeline_barrier(
        cmd,
        vk::PipelineStageFlags::TRANSFER,
        vk::PipelineStageFlags::ALL_COMMANDS,
        vk::DependencyFlags::empty(),
        &[],
        &[],
        &post,
    );
}

/// View (aspecto profundidade) da imagem de profundidade do jogo, criada na
/// primeira vez e destruída junto com a imagem (hook de vkDestroyImage).
pub unsafe fn depth_view(d: &state::DeviceData, f: &Found) -> Option<vk::ImageView> {
    let img = f.depth?;
    let mut s = st();
    if let Some(v) = s.depth_views.get(&img.as_raw()) {
        return Some(*v);
    }
    let r = d.fns.create_image_view(
        &vk::ImageViewCreateInfo::default()
            .image(img)
            .view_type(vk::ImageViewType::TYPE_2D)
            .format(f.depth_format)
            .subresource_range(vk::ImageSubresourceRange {
                aspect_mask: vk::ImageAspectFlags::DEPTH,
                base_mip_level: 0,
                level_count: 1,
                base_array_layer: 0,
                layer_count: 1,
            }),
        None,
    );
    match r {
        Ok(v) => {
            s.depth_views.insert(img.as_raw(), v);
            Some(v)
        }
        Err(e) => {
            log!("profundidade: falha ao criar view: {e:?}");
            None
        }
    }
}

/// Aspectos da imagem de profundidade para barreiras.
pub fn depth_aspects(f: vk::Format) -> vk::ImageAspectFlags {
    match f {
        vk::Format::D16_UNORM_S8_UINT
        | vk::Format::D24_UNORM_S8_UINT
        | vk::Format::D32_SFLOAT_S8_UINT => {
            vk::ImageAspectFlags::DEPTH | vk::ImageAspectFlags::STENCIL
        }
        _ => vk::ImageAspectFlags::DEPTH,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(w: u32, h: u32, samples: vk::SampleCountFlags, format: vk::Format) -> ImgMeta {
        ImgMeta {
            w,
            h,
            samples,
            format,
            depth: is_depth(format),
            usage: vk::ImageUsageFlags::SAMPLED,
        }
    }

    /// Sequência do quadro 1184 do trace do ROSE (handles simplificados).
    #[test]
    fn detecta_cena_do_rose() {
        let s8 = vk::SampleCountFlags::TYPE_8;
        let s1 = vk::SampleCountFlags::TYPE_1;
        let (shadow, msaa, mdepth, resolved, glow_msaa, glow, small_a, small_b, proxy, uidepth) =
            (1u64, 2, 3, 4, 5, 6, 7, 8, 9, 10);
        let mut s = St::default();
        s.images
            .insert(shadow, meta(4096, 4096, s1, vk::Format::D32_SFLOAT));
        s.images
            .insert(msaa, meta(2560, 1440, s8, vk::Format::R8G8B8A8_UNORM));
        s.images
            .insert(mdepth, meta(2560, 1440, s8, vk::Format::D32_SFLOAT));
        s.images
            .insert(resolved, meta(2560, 1440, s1, vk::Format::R8G8B8A8_UNORM));
        s.images
            .insert(glow_msaa, meta(2560, 1440, s8, vk::Format::R8G8B8A8_UNORM));
        s.images
            .insert(glow, meta(2560, 1440, s1, vk::Format::R8G8B8A8_UNORM));
        s.images
            .insert(small_a, meta(853, 480, s1, vk::Format::R8G8B8A8_UNORM));
        s.images
            .insert(small_b, meta(853, 480, s1, vk::Format::R8G8B8A8_UNORM));
        s.images.insert(
            uidepth,
            meta(2560, 1440, s1, vk::Format::D32_SFLOAT_S8_UINT),
        );
        s.proxies.insert(proxy);
        let ca = vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL;
        let da = vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL;
        let td = vk::ImageLayout::TRANSFER_DST_OPTIMAL;
        let sr = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
        let full = |atts: Vec<(u64, vk::ImageLayout)>| Ev::Pass {
            atts,
            w: 2560,
            h: 1440,
        };
        let evs = vec![
            Ev::Pass {
                atts: vec![(shadow, da)],
                w: 4096,
                h: 4096,
            },
            full(vec![(msaa, ca), (mdepth, da)]),
            Ev::Write {
                img: resolved,
                layout: td,
            },
            full(vec![(glow_msaa, ca), (mdepth, da)]),
            Ev::Write {
                img: glow,
                layout: td,
            },
            Ev::Barrier {
                img: glow,
                layout: sr,
            },
            Ev::Pass {
                atts: vec![(small_a, ca)],
                w: 853,
                h: 480,
            },
            Ev::Pass {
                atts: vec![(small_b, ca)],
                w: 853,
                h: 480,
            },
            Ev::Pass {
                atts: vec![(small_a, ca)],
                w: 853,
                h: 480,
            },
            full(vec![(msaa, ca), (mdepth, da)]),
            Ev::Write {
                img: resolved,
                layout: td,
            },
            Ev::Barrier {
                img: resolved,
                layout: sr,
            },
            full(vec![(proxy, ca), (uidepth, da)]),
            // Depois do passe do proxy o jogo ainda pode mexer no layout.
            Ev::Barrier {
                img: resolved,
                layout: td,
            },
        ];
        let mut early_evs = Vec::new();
        for (k, e) in evs.iter().enumerate() {
            early_evs.push(match e {
                Ev::Pass { atts, w, h } => Ev::Pass {
                    atts: atts.clone(),
                    w: *w,
                    h: *h,
                },
                Ev::Write { img, layout } => Ev::Write {
                    img: *img,
                    layout: *layout,
                },
                Ev::Barrier { img, layout } => Ev::Barrier {
                    img: *img,
                    layout: *layout,
                },
                Ev::Early => Ev::Early,
            });
            // Primeiro resolve da cena (evento 2): a camada copia logo depois.
            if k == 2 {
                early_evs.push(Ev::Early);
            }
        }
        let mut s2 = St {
            images: s.images.clone(),
            proxies: s.proxies.clone(),
            ..Default::default()
        };
        process(&mut s, &evs);
        let f = s.found.expect("cena detectada");
        assert_eq!(f.scene.as_raw(), resolved);
        assert_eq!(f.depth.map(|d| d.as_raw()), Some(mdepth));
        // Layout no fim do submit (o que vale no present).
        assert_eq!(f.scene_layout, td);
        assert_eq!(f.depth_layout, da);
        assert_eq!((f.w, f.h), (2560, 1440));

        // Modo cedo: a cena vira a nossa cópia do primeiro resolve.
        let ours = 77u64;
        s2.early = Some(EarlyImg {
            image: vk::Image::from_raw(ours),
            mem: vk::DeviceMemory::null(),
            w: 2560,
            h: 1440,
            src: resolved,
        });
        process(&mut s2, &early_evs);
        let f = s2.found.expect("cena detectada");
        assert_eq!(f.scene.as_raw(), resolved);
        assert_eq!(f.early.map(|e| e.as_raw()), Some(ours));
        assert_eq!(s2.last_scene, Some(resolved));

        // Quadro em que nomes/partículas/brilho vão para outra imagem 1x (com
        // profundidade 1x própria): ela é a cena final; a profundidade e a
        // cena principal (cópia cedo) continuam as do passe MSAA.
        let (extra, extra_depth) = (20u64, 21u64);
        s2.images
            .insert(extra, meta(2560, 1440, s1, vk::Format::R8G8B8A8_UNORM));
        s2.images
            .insert(extra_depth, meta(2560, 1440, s1, vk::Format::D32_SFLOAT));
        let evs = vec![
            full(vec![(msaa, ca), (mdepth, da)]),
            Ev::Write {
                img: resolved,
                layout: td,
            },
            Ev::Early,
            full(vec![(extra, ca), (extra_depth, da)]),
            full(vec![(proxy, ca), (uidepth, da)]),
        ];
        process(&mut s2, &evs);
        let f = s2.found.expect("cena detectada");
        assert_eq!(f.scene.as_raw(), extra);
        assert_eq!(f.depth.map(|d| d.as_raw()), Some(mdepth));
        assert_eq!(f.early.map(|e| e.as_raw()), Some(ours));
        assert_eq!(s2.last_scene, Some(resolved));
    }

    /// Jogo que desenha direto no backbuffer (como o vkcube): nada a capturar.
    #[test]
    fn sem_cena_separada() {
        let mut s = St::default();
        s.images.insert(
            2,
            meta(
                500,
                500,
                vk::SampleCountFlags::TYPE_1,
                vk::Format::D16_UNORM,
            ),
        );
        s.proxies.insert(1);
        let evs = vec![Ev::Pass {
            atts: vec![
                (1, vk::ImageLayout::PRESENT_SRC_KHR),
                (2, vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL),
            ],
            w: 500,
            h: 500,
        }];
        process(&mut s, &evs);
        assert!(s.found.is_none());
    }
}
