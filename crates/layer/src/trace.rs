//! `ROSE_FSR_TRACE=N`: registra no log a estrutura do N-ésimo quadro do jogo.
//! `ROSE_FSR_TRACE=arquivo`: registra o quadro seguinte a cada vez que o
//! arquivo `~/.cache/rose-fsr/trace-agora` aparece (e o apaga).
//! `ROSE_FSR_TRACE=every:S`: registra um quadro a cada S segundos.
//! (render passes, anexos, draws, cópias, pipelines e os nomes de debug dos
//! shaders). Serve para descobrir onde termina a cena 3D e começa a interface,
//! e onde está a profundidade. Só observa: não altera nenhum comando.
//!
//! Os hooks de criação ficam ativos desde o início (para conhecer imagens,
//! views, framebuffers, render passes e pipelines criados antes do quadro);
//! os de gravação acumulam eventos por command buffer, e o `vkQueueSubmit` do
//! quadro escolhido despeja tudo no log.

use crate::state::{self, key};
use ash::vk::{self, Handle};
use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, c_char};
use std::fmt::Write as _;
use std::mem::transmute;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

enum Mode {
    Frame(u64),
    File(std::path::PathBuf),
    Every(std::time::Duration),
}

fn mode() -> Option<&'static Mode> {
    static M: OnceLock<Option<Mode>> = OnceLock::new();
    M.get_or_init(|| {
        let v = std::env::var("ROSE_FSR_TRACE").ok()?;
        let v = v.trim();
        if let Some(secs) = v.strip_prefix("every:") {
            let s: f64 = secs.trim().parse().ok()?;
            Some(Mode::Every(std::time::Duration::from_secs_f64(s.max(1.0))))
        } else if v == "arquivo" || v == "file" {
            let dir = std::env::var_os("XDG_CACHE_HOME")
                .map(std::path::PathBuf::from)
                .or_else(|| {
                    std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".cache"))
                })?
                .join("rose-fsr");
            Some(Mode::File(dir.join("trace-agora")))
        } else {
            Some(Mode::Frame(v.parse().ok()?))
        }
    })
    .as_ref()
}

/// Trace habilitado (hooks instalados).
pub fn target() -> Option<()> {
    mode().map(|_| ())
}

static FRAME: AtomicU64 = AtomicU64::new(0);
/// Quadro sendo registrado agora (u64::MAX = nenhum).
static ACTIVE: AtomicU64 = AtomicU64::new(u64::MAX);

fn tracing_now() -> bool {
    ACTIVE.load(Ordering::Relaxed) == FRAME.load(Ordering::Relaxed)
}

struct ImgInfo {
    format: vk::Format,
    w: u32,
    h: u32,
    samples: vk::SampleCountFlags,
    usage: vk::ImageUsageFlags,
    mips: u32,
    layers: u32,
}

struct AttInfo {
    format: vk::Format,
    samples: vk::SampleCountFlags,
    load: vk::AttachmentLoadOp,
    store: vk::AttachmentStoreOp,
    initial: vk::ImageLayout,
    fin: vk::ImageLayout,
}

struct RpInfo {
    atts: Vec<AttInfo>,
    subpasses: u32,
}

struct FbInfo {
    views: Vec<u64>,
    w: u32,
    h: u32,
}

#[derive(Default)]
struct Pass {
    head: String,
    draws: u32,
    indexed: u32,
    indirect: u32,
    elems: u64,
    pipes: Vec<u64>,
}

enum Ev {
    Pass(Pass),
    Line(String),
}

#[derive(Default)]
struct Cmd {
    evs: Vec<Ev>,
    in_pass: bool,
    pipe_outside: Vec<u64>,
    draws_outside: u32,
}

#[derive(Default)]
struct St {
    images: HashMap<u64, ImgInfo>,
    proxies: HashSet<u64>,
    views: HashMap<u64, u64>,
    fbs: HashMap<u64, FbInfo>,
    rps: HashMap<u64, RpInfo>,
    modules: HashMap<u64, Vec<String>>,
    pipes: HashMap<u64, String>,
    cmds: HashMap<u64, Cmd>,
    logged_pipes: HashSet<u64>,
}

fn st() -> std::sync::MutexGuard<'static, St> {
    static S: OnceLock<Mutex<St>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(St::default()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// Chamado pela camada para as imagens proxy (que ela cria sem passar pelos hooks).
pub fn mark_proxy(img: vk::Image) {
    if target().is_some() {
        st().proxies.insert(img.as_raw());
    }
}

/// Chamado em cada vkQueuePresentKHR do jogo.
pub fn frame_end() {
    let Some(m) = mode() else { return };
    let f = FRAME.fetch_add(1, Ordering::Relaxed) + 1;
    if ACTIVE.load(Ordering::Relaxed) == f - 1 {
        log!("trace: ===== fim do quadro {} =====", f - 1);
        ACTIVE.store(u64::MAX, Ordering::Relaxed);
    }
    let start = match m {
        Mode::Frame(n) => *n == f,
        Mode::File(p) => p.exists() && std::fs::remove_file(p).is_ok(),
        Mode::Every(every) => {
            static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
            let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
            let now = std::time::Instant::now();
            match *last {
                None => {
                    *last = Some(now);
                    false
                }
                Some(l) if now.duration_since(l) >= *every => {
                    *last = Some(now);
                    true
                }
                _ => false,
            }
        }
    };
    if start {
        ACTIVE.store(f, Ordering::Relaxed);
        log!("trace: ===== início do quadro {f} =====");
    }
}

fn img_desc(s: &St, img: u64) -> String {
    if s.proxies.contains(&img) {
        return format!("PROXY({img:#x})");
    }
    match s.images.get(&img) {
        Some(i) => {
            let mut t = format!("{img:#x} {:?} {}x{}", i.format, i.w, i.h);
            if i.samples != vk::SampleCountFlags::TYPE_1 {
                let _ = write!(t, " {:?}", i.samples);
            }
            if i.mips > 1 || i.layers > 1 {
                let _ = write!(t, " mips={} camadas={}", i.mips, i.layers);
            }
            let _ = write!(t, " uso={:?}", i.usage);
            t
        }
        None => format!("{img:#x}(?)"),
    }
}

fn view_desc(s: &St, view: u64) -> String {
    match s.views.get(&view) {
        Some(&img) => img_desc(s, img),
        None => format!("view {view:#x}(?)"),
    }
}

fn pipe_desc(s: &St, p: u64) -> String {
    s.pipes
        .get(&p)
        .cloned()
        .unwrap_or_else(|| format!("{p:#x}"))
}

// --- SPIR-V: nomes de debug (OpName / OpMemberName) e pontos de entrada ---

fn spirv_names(code: &[u32]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if code.len() < 5 || code[0] != 0x0723_0203 {
        return out;
    }
    let mut i = 5;
    while i < code.len() {
        let wc = (code[i] >> 16) as usize;
        let op = code[i] & 0xffff;
        if wc == 0 || i + wc > code.len() {
            break;
        }
        let lit = |from: usize| -> String {
            let mut bytes = Vec::new();
            'w: for &w in &code[from..i + wc] {
                for b in w.to_le_bytes() {
                    if b == 0 {
                        break 'w;
                    }
                    bytes.push(b);
                }
            }
            String::from_utf8_lossy(&bytes).into_owned()
        };
        let name = match op {
            5 if wc > 2 => Some(lit(i + 2)), // OpName
            6 if wc > 3 => Some(lit(i + 3)), // OpMemberName
            _ => None,
        };
        if let Some(n) = name {
            let boring = n.is_empty()
                || n == "main"
                || n.starts_with("gl_")
                || n.starts_with('_')
                || n.starts_with("param")
                || n.starts_with("type.")
                || n.len() > 48;
            if !boring && !out.contains(&n) {
                out.push(n);
            }
        }
        i += wc;
    }
    out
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
            ImgInfo {
                format: c.format,
                w: c.extent.width,
                h: c.extent.height,
                samples: c.samples,
                usage: c.usage,
                mips: c.mip_levels,
                layers: c.array_layers,
            },
        );
    }
    r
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
        let views = if c.p_attachments.is_null() {
            Vec::new()
        } else {
            std::slice::from_raw_parts(c.p_attachments, c.attachment_count as usize)
                .iter()
                .map(|v| v.as_raw())
                .collect()
        };
        st().fbs.insert(
            (*out).as_raw(),
            FbInfo {
                views,
                w: c.width,
                h: c.height,
            },
        );
    }
    r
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
        let atts = if c.p_attachments.is_null() {
            Vec::new()
        } else {
            std::slice::from_raw_parts(c.p_attachments, c.attachment_count as usize)
                .iter()
                .map(|x| AttInfo {
                    format: x.format,
                    samples: x.samples,
                    load: x.load_op,
                    store: x.store_op,
                    initial: x.initial_layout,
                    fin: x.final_layout,
                })
                .collect()
        };
        st().rps.insert(
            (*out).as_raw(),
            RpInfo {
                atts,
                subpasses: c.subpass_count,
            },
        );
    }
    r
}

static NEXT_RP2: OnceLock<usize> = OnceLock::new();
static NEXT_RP2_KHR: OnceLock<usize> = OnceLock::new();

unsafe fn next_fn(cell: &OnceLock<usize>, d: &state::DeviceData, name: &CStr) -> usize {
    *cell.get_or_init(|| (d.next_gdpa)(d.handle, name.as_ptr()).map_or(0, |f| f as usize))
}

unsafe fn create_render_pass2_common(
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
        let atts = if c.p_attachments.is_null() {
            Vec::new()
        } else {
            std::slice::from_raw_parts(c.p_attachments, c.attachment_count as usize)
                .iter()
                .map(|x| AttInfo {
                    format: x.format,
                    samples: x.samples,
                    load: x.load_op,
                    store: x.store_op,
                    initial: x.initial_layout,
                    fin: x.final_layout,
                })
                .collect()
        };
        st().rps.insert(
            (*out).as_raw(),
            RpInfo {
                atts,
                subpasses: c.subpass_count,
            },
        );
    }
    r
}

unsafe extern "system" fn create_render_pass2(
    device: vk::Device,
    ci: *const vk::RenderPassCreateInfo2<'_>,
    a: *const vk::AllocationCallbacks<'_>,
    out: *mut vk::RenderPass,
) -> vk::Result {
    create_render_pass2_common(&NEXT_RP2, c"vkCreateRenderPass2", device, ci, a, out)
}

unsafe extern "system" fn create_render_pass2_khr(
    device: vk::Device,
    ci: *const vk::RenderPassCreateInfo2<'_>,
    a: *const vk::AllocationCallbacks<'_>,
    out: *mut vk::RenderPass,
) -> vk::Result {
    create_render_pass2_common(&NEXT_RP2_KHR, c"vkCreateRenderPass2KHR", device, ci, a, out)
}

unsafe extern "system" fn create_shader_module(
    device: vk::Device,
    ci: *const vk::ShaderModuleCreateInfo<'_>,
    a: *const vk::AllocationCallbacks<'_>,
    out: *mut vk::ShaderModule,
) -> vk::Result {
    let d = dev!(device);
    let r = (d.fns.fp_v1_0().create_shader_module)(device, ci, a, out);
    if r == vk::Result::SUCCESS {
        let c = &*ci;
        let code = std::slice::from_raw_parts(c.p_code, c.code_size / 4);
        st().modules.insert((*out).as_raw(), spirv_names(code));
    }
    r
}

unsafe extern "system" fn create_graphics_pipelines(
    device: vk::Device,
    cache: vk::PipelineCache,
    n: u32,
    cis: *const vk::GraphicsPipelineCreateInfo<'_>,
    a: *const vk::AllocationCallbacks<'_>,
    out: *mut vk::Pipeline,
) -> vk::Result {
    let d = dev!(device);
    let r = (d.fns.fp_v1_0().create_graphics_pipelines)(device, cache, n, cis, a, out);
    if r == vk::Result::SUCCESS {
        let mut s = st();
        for k in 0..n as usize {
            let c = &*cis.add(k);
            let stages = std::slice::from_raw_parts(c.p_stages, c.stage_count as usize);
            let mut desc = String::new();
            for stg in stages {
                let names = s
                    .modules
                    .get(&stg.module.as_raw())
                    .cloned()
                    .unwrap_or_default();
                let tag = if stg.stage == vk::ShaderStageFlags::VERTEX {
                    "vs"
                } else if stg.stage == vk::ShaderStageFlags::FRAGMENT {
                    "fs"
                } else {
                    "?"
                };
                let shown: Vec<&str> = names.iter().take(10).map(|x| x.as_str()).collect();
                let _ = write!(desc, "{tag}[{}] ", shown.join(","));
            }
            // Estado de blend/profundidade ajuda a separar cena de interface.
            let blend = if c.p_color_blend_state.is_null() {
                false
            } else {
                let cb = &*c.p_color_blend_state;
                cb.attachment_count > 0 && (*cb.p_attachments).blend_enable != 0
            };
            let (dt, dw) = if c.p_depth_stencil_state.is_null() {
                (false, false)
            } else {
                let ds = &*c.p_depth_stencil_state;
                (ds.depth_test_enable != 0, ds.depth_write_enable != 0)
            };
            let _ = write!(
                desc,
                "blend={} ztest={} zwrite={}",
                blend as u8, dt as u8, dw as u8
            );
            s.pipes.insert((*out.add(k)).as_raw(), desc);
        }
    }
    r
}

fn with_cmd(cmd: vk::CommandBuffer, f: impl FnOnce(&mut Cmd, &St)) {
    let mut s = st();
    let mut c = s.cmds.remove(&cmd.as_raw()).unwrap_or_default();
    f(&mut c, &s);
    s.cmds.insert(cmd.as_raw(), c);
}

unsafe extern "system" fn begin_command_buffer(
    cmd: vk::CommandBuffer,
    bi: *const vk::CommandBufferBeginInfo<'_>,
) -> vk::Result {
    let d = dev!(cmd);
    st().cmds.insert(cmd.as_raw(), Cmd::default());
    (d.fns.fp_v1_0().begin_command_buffer)(cmd, bi)
}

unsafe fn begin_pass_common(cmd: vk::CommandBuffer, bi: &vk::RenderPassBeginInfo<'_>) {
    with_cmd(cmd, |c, s| {
        let mut head = format!(
            "render pass {:#x} {}x{}",
            bi.render_pass.as_raw(),
            bi.render_area.extent.width,
            bi.render_area.extent.height
        );
        let rp = s.rps.get(&bi.render_pass.as_raw());
        let fb = s.fbs.get(&bi.framebuffer.as_raw());
        // Framebuffer "imageless": as views vêm no pNext.
        let mut views: Vec<u64> = fb.map(|f| f.views.clone()).unwrap_or_default();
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
        if let Some(fb) = fb {
            let _ = write!(head, " fb {}x{}", fb.w, fb.h);
        }
        if let Some(rp) = rp {
            if rp.subpasses > 1 {
                let _ = write!(head, " subpasses={}", rp.subpasses);
            }
            for (k, a) in rp.atts.iter().enumerate() {
                let img = views
                    .get(k)
                    .map(|v| view_desc(s, *v))
                    .unwrap_or_else(|| "?".into());
                let _ = write!(
                    head,
                    "\n      [{k}] {:?}{} load={:?} store={:?} {:?}->{:?} | {img}",
                    a.format,
                    if a.samples != vk::SampleCountFlags::TYPE_1 {
                        format!(" {:?}", a.samples)
                    } else {
                        String::new()
                    },
                    a.load,
                    a.store,
                    a.initial,
                    a.fin
                );
            }
        }
        c.evs.push(Ev::Pass(Pass {
            head,
            ..Default::default()
        }));
        c.in_pass = true;
    });
}

unsafe extern "system" fn cmd_begin_render_pass(
    cmd: vk::CommandBuffer,
    bi: *const vk::RenderPassBeginInfo<'_>,
    contents: vk::SubpassContents,
) {
    let d = dev_unit!(cmd);
    begin_pass_common(cmd, &*bi);
    (d.fns.fp_v1_0().cmd_begin_render_pass)(cmd, bi, contents)
}

static NEXT_BRP2: OnceLock<usize> = OnceLock::new();
static NEXT_BRP2_KHR: OnceLock<usize> = OnceLock::new();
static NEXT_ERP2: OnceLock<usize> = OnceLock::new();
static NEXT_ERP2_KHR: OnceLock<usize> = OnceLock::new();
static NEXT_BR: OnceLock<usize> = OnceLock::new();
static NEXT_BR_KHR: OnceLock<usize> = OnceLock::new();
static NEXT_ER: OnceLock<usize> = OnceLock::new();
static NEXT_ER_KHR: OnceLock<usize> = OnceLock::new();
static NEXT_SUBMIT2: OnceLock<usize> = OnceLock::new();
static NEXT_SUBMIT2_KHR: OnceLock<usize> = OnceLock::new();

unsafe fn brp2(
    cell: &OnceLock<usize>,
    name: &CStr,
    cmd: vk::CommandBuffer,
    bi: *const vk::RenderPassBeginInfo<'_>,
    si: *const vk::SubpassBeginInfo<'_>,
) {
    let d = dev_unit!(cmd);
    begin_pass_common(cmd, &*bi);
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

fn end_pass(cmd: vk::CommandBuffer) {
    with_cmd(cmd, |c, _| c.in_pass = false);
}

unsafe extern "system" fn cmd_end_render_pass(cmd: vk::CommandBuffer) {
    let d = dev_unit!(cmd);
    end_pass(cmd);
    (d.fns.fp_v1_0().cmd_end_render_pass)(cmd)
}

unsafe fn erp2(
    cell: &OnceLock<usize>,
    name: &CStr,
    cmd: vk::CommandBuffer,
    ei: *const vk::SubpassEndInfo<'_>,
) {
    let d = dev_unit!(cmd);
    end_pass(cmd);
    let f = next_fn(cell, &d, name);
    if f != 0 {
        let f: vk::PFN_vkCmdEndRenderPass2 = transmute(f);
        f(cmd, ei);
    }
}

unsafe extern "system" fn cmd_end_render_pass2(
    cmd: vk::CommandBuffer,
    ei: *const vk::SubpassEndInfo<'_>,
) {
    erp2(&NEXT_ERP2, c"vkCmdEndRenderPass2", cmd, ei)
}

unsafe extern "system" fn cmd_end_render_pass2_khr(
    cmd: vk::CommandBuffer,
    ei: *const vk::SubpassEndInfo<'_>,
) {
    erp2(&NEXT_ERP2_KHR, c"vkCmdEndRenderPass2KHR", cmd, ei)
}

unsafe extern "system" fn cmd_next_subpass(cmd: vk::CommandBuffer, contents: vk::SubpassContents) {
    let d = dev_unit!(cmd);
    with_cmd(cmd, |c, _| {
        c.evs.push(Ev::Pass(Pass {
            head: "  (próximo subpass)".into(),
            ..Default::default()
        }))
    });
    (d.fns.fp_v1_0().cmd_next_subpass)(cmd, contents)
}

unsafe fn br(
    cell: &OnceLock<usize>,
    name: &CStr,
    cmd: vk::CommandBuffer,
    ri: *const vk::RenderingInfo<'_>,
) {
    let d = dev_unit!(cmd);
    with_cmd(cmd, |c, s| {
        let r = &*ri;
        let mut head = format!(
            "dynamic rendering {}x{}",
            r.render_area.extent.width, r.render_area.extent.height
        );
        let cols = if r.p_color_attachments.is_null() {
            &[][..]
        } else {
            std::slice::from_raw_parts(r.p_color_attachments, r.color_attachment_count as usize)
        };
        for (k, a) in cols.iter().enumerate() {
            let _ = write!(
                head,
                "\n      cor[{k}] load={:?} store={:?} {:?} | {}",
                a.load_op,
                a.store_op,
                a.image_layout,
                view_desc(s, a.image_view.as_raw())
            );
        }
        if !r.p_depth_attachment.is_null() {
            let a = &*r.p_depth_attachment;
            let _ = write!(
                head,
                "\n      prof load={:?} store={:?} | {}",
                a.load_op,
                a.store_op,
                view_desc(s, a.image_view.as_raw())
            );
        }
        c.evs.push(Ev::Pass(Pass {
            head,
            ..Default::default()
        }));
        c.in_pass = true;
    });
    let f = next_fn(cell, &d, name);
    if f != 0 {
        let f: vk::PFN_vkCmdBeginRendering = transmute(f);
        f(cmd, ri);
    }
}

unsafe extern "system" fn cmd_begin_rendering(
    cmd: vk::CommandBuffer,
    ri: *const vk::RenderingInfo<'_>,
) {
    br(&NEXT_BR, c"vkCmdBeginRendering", cmd, ri)
}

unsafe extern "system" fn cmd_begin_rendering_khr(
    cmd: vk::CommandBuffer,
    ri: *const vk::RenderingInfo<'_>,
) {
    br(&NEXT_BR_KHR, c"vkCmdBeginRenderingKHR", cmd, ri)
}

unsafe fn er(cell: &OnceLock<usize>, name: &CStr, cmd: vk::CommandBuffer) {
    let d = dev_unit!(cmd);
    end_pass(cmd);
    let f = next_fn(cell, &d, name);
    if f != 0 {
        let f: vk::PFN_vkCmdEndRendering = transmute(f);
        f(cmd);
    }
}

unsafe extern "system" fn cmd_end_rendering(cmd: vk::CommandBuffer) {
    er(&NEXT_ER, c"vkCmdEndRendering", cmd)
}

unsafe extern "system" fn cmd_end_rendering_khr(cmd: vk::CommandBuffer) {
    er(&NEXT_ER_KHR, c"vkCmdEndRenderingKHR", cmd)
}

unsafe extern "system" fn cmd_bind_pipeline(
    cmd: vk::CommandBuffer,
    bp: vk::PipelineBindPoint,
    p: vk::Pipeline,
) {
    let d = dev_unit!(cmd);
    if bp == vk::PipelineBindPoint::GRAPHICS {
        with_cmd(cmd, |c, _| {
            let raw = p.as_raw();
            let in_pass = c.in_pass;
            if in_pass && let Some(Ev::Pass(pass)) = c.evs.last_mut() {
                if !pass.pipes.contains(&raw) {
                    pass.pipes.push(raw);
                }
            } else if !c.pipe_outside.contains(&raw) {
                c.pipe_outside.push(raw);
            }
        });
    }
    (d.fns.fp_v1_0().cmd_bind_pipeline)(cmd, bp, p)
}

fn count_draw(cmd: vk::CommandBuffer, indexed: bool, indirect: bool, elems: u64) {
    with_cmd(cmd, |c, _| {
        if c.in_pass
            && let Some(Ev::Pass(p)) = c.evs.last_mut()
        {
            p.draws += 1;
            p.indexed += indexed as u32;
            p.indirect += indirect as u32;
            p.elems += elems;
        } else {
            c.draws_outside += 1;
        }
    });
}

unsafe extern "system" fn cmd_draw(cmd: vk::CommandBuffer, vc: u32, ic: u32, fv: u32, fi: u32) {
    let d = dev_unit!(cmd);
    count_draw(cmd, false, false, vc as u64 * ic.max(1) as u64);
    (d.fns.fp_v1_0().cmd_draw)(cmd, vc, ic, fv, fi)
}

unsafe extern "system" fn cmd_draw_indexed(
    cmd: vk::CommandBuffer,
    xc: u32,
    ic: u32,
    fx: u32,
    vo: i32,
    fi: u32,
) {
    let d = dev_unit!(cmd);
    count_draw(cmd, true, false, xc as u64 * ic.max(1) as u64);
    (d.fns.fp_v1_0().cmd_draw_indexed)(cmd, xc, ic, fx, vo, fi)
}

unsafe extern "system" fn cmd_draw_indirect(
    cmd: vk::CommandBuffer,
    b: vk::Buffer,
    o: u64,
    n: u32,
    s: u32,
) {
    let d = dev_unit!(cmd);
    count_draw(cmd, false, true, 0);
    (d.fns.fp_v1_0().cmd_draw_indirect)(cmd, b, o, n, s)
}

unsafe extern "system" fn cmd_draw_indexed_indirect(
    cmd: vk::CommandBuffer,
    b: vk::Buffer,
    o: u64,
    n: u32,
    s: u32,
) {
    let d = dev_unit!(cmd);
    count_draw(cmd, true, true, 0);
    (d.fns.fp_v1_0().cmd_draw_indexed_indirect)(cmd, b, o, n, s)
}

fn line(cmd: vk::CommandBuffer, f: impl FnOnce(&St) -> String) {
    with_cmd(cmd, |c, s| {
        let l = f(s);
        c.evs.push(Ev::Line(l));
    });
}

unsafe extern "system" fn cmd_dispatch(cmd: vk::CommandBuffer, x: u32, y: u32, z: u32) {
    let d = dev_unit!(cmd);
    line(cmd, |_| format!("dispatch {x}x{y}x{z}"));
    (d.fns.fp_v1_0().cmd_dispatch)(cmd, x, y, z)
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
    line(cmd, |s| {
        format!(
            "copy image {} -> {}",
            img_desc(s, src.as_raw()),
            img_desc(s, dst.as_raw())
        )
    });
    (d.fns.fp_v1_0().cmd_copy_image)(cmd, src, sl, dst, dl, n, r)
}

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
    line(cmd, |s| {
        format!(
            "blit {} -> {}",
            img_desc(s, src.as_raw()),
            img_desc(s, dst.as_raw())
        )
    });
    (d.fns.fp_v1_0().cmd_blit_image)(cmd, src, sl, dst, dl, n, r, f)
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
    line(cmd, |s| {
        format!(
            "resolve {} -> {}",
            img_desc(s, src.as_raw()),
            img_desc(s, dst.as_raw())
        )
    });
    (d.fns.fp_v1_0().cmd_resolve_image)(cmd, src, sl, dst, dl, n, r)
}

unsafe extern "system" fn cmd_copy_buffer_to_image(
    cmd: vk::CommandBuffer,
    b: vk::Buffer,
    dst: vk::Image,
    dl: vk::ImageLayout,
    n: u32,
    r: *const vk::BufferImageCopy,
) {
    let d = dev_unit!(cmd);
    line(cmd, |s| {
        format!("upload buffer -> {}", img_desc(s, dst.as_raw()))
    });
    (d.fns.fp_v1_0().cmd_copy_buffer_to_image)(cmd, b, dst, dl, n, r)
}

unsafe extern "system" fn cmd_copy_image_to_buffer(
    cmd: vk::CommandBuffer,
    src: vk::Image,
    sl: vk::ImageLayout,
    b: vk::Buffer,
    n: u32,
    r: *const vk::BufferImageCopy,
) {
    let d = dev_unit!(cmd);
    line(cmd, |s| {
        format!("readback {} -> buffer", img_desc(s, src.as_raw()))
    });
    (d.fns.fp_v1_0().cmd_copy_image_to_buffer)(cmd, src, sl, b, n, r)
}

unsafe extern "system" fn cmd_clear_color_image(
    cmd: vk::CommandBuffer,
    img: vk::Image,
    l: vk::ImageLayout,
    c: *const vk::ClearColorValue,
    n: u32,
    r: *const vk::ImageSubresourceRange,
) {
    let d = dev_unit!(cmd);
    line(cmd, |s| {
        format!("clear color {}", img_desc(s, img.as_raw()))
    });
    (d.fns.fp_v1_0().cmd_clear_color_image)(cmd, img, l, c, n, r)
}

unsafe extern "system" fn cmd_clear_depth_stencil_image(
    cmd: vk::CommandBuffer,
    img: vk::Image,
    l: vk::ImageLayout,
    c: *const vk::ClearDepthStencilValue,
    n: u32,
    r: *const vk::ImageSubresourceRange,
) {
    let d = dev_unit!(cmd);
    line(cmd, |s| {
        format!("clear depth {}", img_desc(s, img.as_raw()))
    });
    (d.fns.fp_v1_0().cmd_clear_depth_stencil_image)(cmd, img, l, c, n, r)
}

fn dump_cmds(family: u32, cmds: &[vk::CommandBuffer]) {
    let mut s = st();
    for (k, cmd) in cmds.iter().enumerate() {
        let Some(c) = s.cmds.remove(&cmd.as_raw()) else {
            log!(
                "trace: submit família {family} cmd[{k}] {:#x}: sem eventos",
                cmd.as_raw()
            );
            continue;
        };
        let mut out = format!(
            "trace: submit família {family} cmd[{k}] {:#x}: {} eventos",
            cmd.as_raw(),
            c.evs.len()
        );
        let mut new_pipes: Vec<u64> = Vec::new();
        for (i, ev) in c.evs.iter().enumerate() {
            match ev {
                Ev::Line(l) => {
                    let _ = write!(out, "\n  #{i} {l}");
                }
                Ev::Pass(p) => {
                    let _ = write!(
                        out,
                        "\n  #{i} {}\n      draws={} (indexados {}, indiretos {}) elementos={} pipelines={:x?}",
                        p.head, p.draws, p.indexed, p.indirect, p.elems, p.pipes
                    );
                    for &pp in &p.pipes {
                        if !new_pipes.contains(&pp) {
                            new_pipes.push(pp);
                        }
                    }
                }
            }
        }
        if c.draws_outside > 0 {
            let _ = write!(out, "\n  ({} draws fora de render pass)", c.draws_outside);
        }
        // Descrição de cada pipeline usado (uma vez por execução).
        for pp in new_pipes {
            if s.logged_pipes.insert(pp) {
                let _ = write!(out, "\n  pipeline {pp:#x}: {}", pipe_desc(&s, pp));
            }
        }
        log!("{out}");
        s.cmds.insert(cmd.as_raw(), c);
    }
}

unsafe extern "system" fn queue_submit(
    queue: vk::Queue,
    n: u32,
    submits: *const vk::SubmitInfo<'_>,
    fence: vk::Fence,
) -> vk::Result {
    let d = dev!(queue);
    if tracing_now() {
        let fam = d.queue_family(queue);
        for k in 0..n as usize {
            let si = &*submits.add(k);
            if si.command_buffer_count > 0 {
                let cmds = std::slice::from_raw_parts(
                    si.p_command_buffers,
                    si.command_buffer_count as usize,
                );
                dump_cmds(fam, cmds);
            }
        }
    }
    (d.fns.fp_v1_0().queue_submit)(queue, n, submits, fence)
}

unsafe fn submit2(
    cell: &OnceLock<usize>,
    name: &CStr,
    queue: vk::Queue,
    n: u32,
    submits: *const vk::SubmitInfo2<'_>,
    fence: vk::Fence,
) -> vk::Result {
    let d = dev!(queue);
    if tracing_now() {
        let fam = d.queue_family(queue);
        for k in 0..n as usize {
            let si = &*submits.add(k);
            let infos = std::slice::from_raw_parts(
                si.p_command_buffer_infos,
                si.command_buffer_info_count as usize,
            );
            let cmds: Vec<vk::CommandBuffer> = infos.iter().map(|i| i.command_buffer).collect();
            dump_cmds(fam, &cmds);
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
    submit2(&NEXT_SUBMIT2, c"vkQueueSubmit2", queue, n, s, f)
}

unsafe extern "system" fn queue_submit2_khr(
    queue: vk::Queue,
    n: u32,
    s: *const vk::SubmitInfo2<'_>,
    f: vk::Fence,
) -> vk::Result {
    submit2(&NEXT_SUBMIT2_KHR, c"vkQueueSubmit2KHR", queue, n, s, f)
}

macro_rules! pfn {
    ($f:expr, $t:ty) => {
        Some(transmute::<*const (), unsafe extern "system" fn()>(
            $f as $t as *const (),
        ))
    };
}

/// Hooks do trace (só quando ROSE_FSR_TRACE está definido).
pub unsafe fn hook(name: &CStr) -> vk::PFN_vkVoidFunction {
    target()?;
    match name.to_bytes() {
        b"vkCreateImage" => pfn!(create_image, vk::PFN_vkCreateImage),
        b"vkCreateImageView" => pfn!(create_image_view, vk::PFN_vkCreateImageView),
        b"vkCreateFramebuffer" => pfn!(create_framebuffer, vk::PFN_vkCreateFramebuffer),
        b"vkCreateRenderPass" => pfn!(create_render_pass, vk::PFN_vkCreateRenderPass),
        b"vkCreateRenderPass2" => pfn!(create_render_pass2, vk::PFN_vkCreateRenderPass2),
        b"vkCreateRenderPass2KHR" => pfn!(create_render_pass2_khr, vk::PFN_vkCreateRenderPass2),
        b"vkCreateShaderModule" => pfn!(create_shader_module, vk::PFN_vkCreateShaderModule),
        b"vkCreateGraphicsPipelines" => {
            pfn!(create_graphics_pipelines, vk::PFN_vkCreateGraphicsPipelines)
        }
        b"vkBeginCommandBuffer" => pfn!(begin_command_buffer, vk::PFN_vkBeginCommandBuffer),
        b"vkCmdBeginRenderPass" => pfn!(cmd_begin_render_pass, vk::PFN_vkCmdBeginRenderPass),
        b"vkCmdBeginRenderPass2" => pfn!(cmd_begin_render_pass2, vk::PFN_vkCmdBeginRenderPass2),
        b"vkCmdBeginRenderPass2KHR" => {
            pfn!(cmd_begin_render_pass2_khr, vk::PFN_vkCmdBeginRenderPass2)
        }
        b"vkCmdNextSubpass" => pfn!(cmd_next_subpass, vk::PFN_vkCmdNextSubpass),
        b"vkCmdEndRenderPass" => pfn!(cmd_end_render_pass, vk::PFN_vkCmdEndRenderPass),
        b"vkCmdEndRenderPass2" => pfn!(cmd_end_render_pass2, vk::PFN_vkCmdEndRenderPass2),
        b"vkCmdEndRenderPass2KHR" => pfn!(cmd_end_render_pass2_khr, vk::PFN_vkCmdEndRenderPass2),
        b"vkCmdBeginRendering" => pfn!(cmd_begin_rendering, vk::PFN_vkCmdBeginRendering),
        b"vkCmdBeginRenderingKHR" => pfn!(cmd_begin_rendering_khr, vk::PFN_vkCmdBeginRendering),
        b"vkCmdEndRendering" => pfn!(cmd_end_rendering, vk::PFN_vkCmdEndRendering),
        b"vkCmdEndRenderingKHR" => pfn!(cmd_end_rendering_khr, vk::PFN_vkCmdEndRendering),
        b"vkCmdBindPipeline" => pfn!(cmd_bind_pipeline, vk::PFN_vkCmdBindPipeline),
        b"vkCmdDraw" => pfn!(cmd_draw, vk::PFN_vkCmdDraw),
        b"vkCmdDrawIndexed" => pfn!(cmd_draw_indexed, vk::PFN_vkCmdDrawIndexed),
        b"vkCmdDrawIndirect" => pfn!(cmd_draw_indirect, vk::PFN_vkCmdDrawIndirect),
        b"vkCmdDrawIndexedIndirect" => {
            pfn!(cmd_draw_indexed_indirect, vk::PFN_vkCmdDrawIndexedIndirect)
        }
        b"vkCmdDispatch" => pfn!(cmd_dispatch, vk::PFN_vkCmdDispatch),
        b"vkCmdCopyImage" => pfn!(cmd_copy_image, vk::PFN_vkCmdCopyImage),
        b"vkCmdBlitImage" => pfn!(cmd_blit_image, vk::PFN_vkCmdBlitImage),
        b"vkCmdResolveImage" => pfn!(cmd_resolve_image, vk::PFN_vkCmdResolveImage),
        b"vkCmdCopyBufferToImage" => pfn!(cmd_copy_buffer_to_image, vk::PFN_vkCmdCopyBufferToImage),
        b"vkCmdCopyImageToBuffer" => pfn!(cmd_copy_image_to_buffer, vk::PFN_vkCmdCopyImageToBuffer),
        b"vkCmdClearColorImage" => pfn!(cmd_clear_color_image, vk::PFN_vkCmdClearColorImage),
        b"vkCmdClearDepthStencilImage" => {
            pfn!(
                cmd_clear_depth_stencil_image,
                vk::PFN_vkCmdClearDepthStencilImage
            )
        }
        b"vkQueueSubmit" => pfn!(queue_submit, vk::PFN_vkQueueSubmit),
        b"vkQueueSubmit2" => pfn!(queue_submit2, vk::PFN_vkQueueSubmit2),
        b"vkQueueSubmit2KHR" => pfn!(queue_submit2_khr, vk::PFN_vkQueueSubmit2),
        _ => None,
    }
}

/// Lista as extensões de dispositivo que o jogo habilitou (só com trace).
pub unsafe fn log_device_extensions(ci: &vk::DeviceCreateInfo<'_>) {
    if target().is_none() || ci.pp_enabled_extension_names.is_null() {
        return;
    }
    let names: Vec<String> = std::slice::from_raw_parts(
        ci.pp_enabled_extension_names,
        ci.enabled_extension_count as usize,
    )
    .iter()
    .map(|&p: &*const c_char| CStr::from_ptr(p).to_string_lossy().into_owned())
    .collect();
    log!(
        "trace: extensões de dispositivo do jogo: {}",
        names.join(" ")
    );
}
