//! Proxy swapchain: hooks e modo síncrono (fase 2).
//!
//! O jogo recebe, em vkGetSwapchainImagesKHR, imagens criadas pela camada
//! ("proxies"). Há dois modos:
//!
//! * **Threaded** (padrão, fase 3): ver `threaded.rs`. Uma thread própria, com
//!   fila própria, adquire/apresenta o swapchain real no seu ritmo. Base da
//!   geração de quadros.
//! * **Sync** (fallback): acquire 1:1 com o swapchain real; no present, cópia
//!   proxy[i] -> real[i] na fila do jogo.

use crate::common::{self, Proxy, Stats};
use crate::state::{self, DeviceData, key};
use crate::threaded;
use ash::vk::{self, Handle};
use std::sync::Arc;
use std::time::Instant;

pub enum Entry {
    Sync(Box<SyncSwapchain>),
    Threaded(Arc<threaded::Shared>),
}

impl Entry {
    fn proxy_images(&self) -> Vec<vk::Image> {
        match self {
            Entry::Sync(s) => s.proxies.iter().map(|p| p.0).collect(),
            Entry::Threaded(t) => t.proxies.iter().map(|p| p.0).collect(),
        }
    }

    unsafe fn destroy(self, d: &DeviceData) {
        match self {
            Entry::Sync(mut s) => s.destroy(d),
            Entry::Threaded(t) => threaded::destroy(&t),
        }
    }
}

// ---------------------------------------------------------------------------
// Modo síncrono
// ---------------------------------------------------------------------------

struct Frames {
    family: u32,
    pool: vk::CommandPool,
    cmds: Vec<vk::CommandBuffer>,
    fences: Vec<vk::Fence>,
    sems: Vec<vk::Semaphore>,
}

pub struct SyncSwapchain {
    real_images: Vec<vk::Image>,
    proxies: Vec<Proxy>,
    extent: vk::Extent2D,
    layers: u32,
    frames: Option<Frames>,
    presented: u64,
    stats: Stats,
}

impl SyncSwapchain {
    unsafe fn ensure_frames(&mut self, d: &DeviceData, family: u32) -> Result<(), vk::Result> {
        if self.frames.as_ref().is_some_and(|f| f.family == family) {
            return Ok(());
        }
        self.destroy_frames(d);
        let n = self.real_images.len() as u32;
        let (pool, cmds) = common::create_commands(d, family, n)?;
        let mut f = Frames {
            family,
            pool,
            cmds,
            fences: Vec::new(),
            sems: Vec::new(),
        };
        let res = (|| {
            for _ in 0..n {
                f.fences.push(d.fns.create_fence(
                    &vk::FenceCreateInfo::default().flags(vk::FenceCreateFlags::SIGNALED),
                    None,
                )?);
                f.sems.push(
                    d.fns
                        .create_semaphore(&vk::SemaphoreCreateInfo::default(), None)?,
                );
            }
            Ok(())
        })();
        self.frames = Some(f);
        if let Err(e) = res {
            self.destroy_frames(d);
            return Err(e);
        }
        Ok(())
    }

    unsafe fn destroy_frames(&mut self, d: &DeviceData) {
        let Some(f) = self.frames.take() else { return };
        let dev = &d.fns;
        if !f.fences.is_empty() {
            let _ = dev.wait_for_fences(&f.fences, true, u64::MAX);
        }
        for s in f.sems {
            dev.destroy_semaphore(s, None);
        }
        for fe in f.fences {
            dev.destroy_fence(fe, None);
        }
        if !f.cmds.is_empty() {
            dev.free_command_buffers(f.pool, &f.cmds);
        }
        dev.destroy_command_pool(f.pool, None);
    }

    unsafe fn destroy(&mut self, d: &DeviceData) {
        log!(
            "swapchain (sync) destruído ({} quadros apresentados)",
            self.presented
        );
        self.destroy_frames(d);
        common::destroy_proxies(d, &mut self.proxies);
    }

    /// Copia proxy[idx] -> real[idx] na fila do jogo. Devolve o semáforo do present.
    unsafe fn blit(
        &mut self,
        d: &DeviceData,
        queue: vk::Queue,
        family: u32,
        idx: u32,
        waits: &[vk::Semaphore],
    ) -> Result<vk::Semaphore, vk::Result> {
        let t0 = Instant::now();
        let i = idx as usize;
        if i >= self.real_images.len() {
            return Err(vk::Result::ERROR_OUT_OF_DATE_KHR);
        }
        self.ensure_frames(d, family)?;
        let f = self
            .frames
            .as_ref()
            .ok_or(vk::Result::ERROR_INITIALIZATION_FAILED)?;
        let dev = &d.fns;
        let (cmd, fence, sem) = (f.cmds[i], f.fences[i], f.sems[i]);

        dev.wait_for_fences(&[fence], true, u64::MAX)?;
        dev.reset_fences(&[fence])?;
        common::record_copy(
            dev,
            cmd,
            self.proxies[i].0,
            self.real_images[i],
            self.extent,
            self.layers,
        )?;

        let stages = vec![vk::PipelineStageFlags::TRANSFER; waits.len()];
        let cmds = [cmd];
        let signals = [sem];
        let submit = vk::SubmitInfo::default()
            .wait_semaphores(waits)
            .wait_dst_stage_mask(&stages)
            .command_buffers(&cmds)
            .signal_semaphores(&signals);
        dev.queue_submit(queue, &[submit], fence)?;

        if self.presented == 0 {
            log!(
                "proxy swapchain (sync) ativo: {} imagens {}x{} (família {family})",
                self.real_images.len(),
                self.extent.width,
                self.extent.height,
            );
        }
        self.presented += 1;
        self.stats.game_frames += 1;
        self.stats.presents += 1;
        self.stats.cpu(t0.elapsed());
        self.stats.tick("sync");
        Ok(sem)
    }
}

unsafe fn build_sync(
    d: &DeviceData,
    swapchain: vk::SwapchainKHR,
    ci: &vk::SwapchainCreateInfoKHR<'_>,
) -> Result<SyncSwapchain, vk::Result> {
    let real_images = common::get_real_images(d, swapchain)?;
    let families: Vec<u32> = if ci.image_sharing_mode == vk::SharingMode::CONCURRENT
        && !ci.p_queue_family_indices.is_null()
    {
        std::slice::from_raw_parts(
            ci.p_queue_family_indices,
            ci.queue_family_index_count as usize,
        )
        .to_vec()
    } else {
        Vec::new()
    };
    let proxies = common::create_proxies(d, ci, real_images.len(), &families)?;
    Ok(SyncSwapchain {
        real_images,
        proxies,
        extent: ci.image_extent,
        layers: ci.image_array_layers.max(1),
        frames: None,
        presented: 0,
        stats: Stats::new(),
    })
}

// ---------------------------------------------------------------------------
// Hooks
// ---------------------------------------------------------------------------

pub unsafe extern "system" fn create_swapchain(
    device: vk::Device,
    ci: *const vk::SwapchainCreateInfoKHR<'_>,
    alloc: *const vk::AllocationCallbacks<'_>,
    out: *mut vk::SwapchainKHR,
) -> vk::Result {
    let Some(d) = state::device(key(device)) else {
        return vk::Result::ERROR_INITIALIZATION_FAILED;
    };
    let next = d.swap.create_swapchain_khr;
    let c = &*ci;
    log!(
        "vkCreateSwapchainKHR: {}x{} {:?} {:?} min={} usage={:?} present={:?}",
        c.image_extent.width,
        c.image_extent.height,
        c.image_format,
        c.image_color_space,
        c.min_image_count,
        c.image_usage,
        c.present_mode
    );

    if state::passthrough() || !common::proxy_supported(&d, c) {
        return next(device, ci, alloc, out);
    }

    // Modo com thread, se tivermos fila própria capaz de apresentar nessa superfície.
    if let Some(own) = &d.own_queue {
        if common::surface_supports_family(&d, c.surface, own.family) {
            return match threaded::create(&d, c, alloc, out) {
                Ok(sh) => {
                    if let Ok(mut m) = d.swapchains.lock() {
                        m.insert((*out).as_raw(), Entry::Threaded(sh));
                    }
                    vk::Result::SUCCESS
                }
                Err(e) => e,
            };
        }
        log!(
            "família {} não apresenta nesta superfície: modo sync",
            own.family
        );
    }

    let mut mci = *c;
    mci.image_usage |= vk::ImageUsageFlags::TRANSFER_DST;
    let r = next(device, &mci, alloc, out);
    if r != vk::Result::SUCCESS {
        log!("vkCreateSwapchainKHR falhou: {r:?}");
        return r;
    }
    match build_sync(&d, *out, c) {
        Ok(sc) => {
            log!("proxy (sync) criado: {} imagens", sc.real_images.len());
            if let Ok(mut m) = d.swapchains.lock() {
                m.insert((*out).as_raw(), Entry::Sync(Box::new(sc)));
            }
        }
        // O swapchain real continua válido; seguimos sem proxy.
        Err(e) => log!("falha ao criar proxies ({e:?}); seguindo em passthrough"),
    }
    vk::Result::SUCCESS
}

pub unsafe extern "system" fn destroy_swapchain(
    device: vk::Device,
    swapchain: vk::SwapchainKHR,
    alloc: *const vk::AllocationCallbacks<'_>,
) {
    let Some(d) = state::device(key(device)) else {
        return;
    };
    let removed = d
        .swapchains
        .lock()
        .ok()
        .and_then(|mut m| m.remove(&swapchain.as_raw()));
    if let Some(e) = removed {
        e.destroy(&d);
    }
    (d.swap.destroy_swapchain_khr)(device, swapchain, alloc);
}

pub unsafe extern "system" fn get_swapchain_images(
    device: vk::Device,
    swapchain: vk::SwapchainKHR,
    count: *mut u32,
    images: *mut vk::Image,
) -> vk::Result {
    let Some(d) = state::device(key(device)) else {
        return vk::Result::ERROR_INITIALIZATION_FAILED;
    };
    let proxies: Option<Vec<vk::Image>> = d
        .swapchains
        .lock()
        .ok()
        .and_then(|m| m.get(&swapchain.as_raw()).map(Entry::proxy_images));
    let Some(proxies) = proxies else {
        return (d.swap.get_swapchain_images_khr)(device, swapchain, count, images);
    };
    if images.is_null() {
        *count = proxies.len() as u32;
        return vk::Result::SUCCESS;
    }
    let n = (*count as usize).min(proxies.len());
    std::ptr::copy_nonoverlapping(proxies.as_ptr(), images, n);
    *count = n as u32;
    if n < proxies.len() {
        vk::Result::INCOMPLETE
    } else {
        vk::Result::SUCCESS
    }
}

fn threaded_of(d: &DeviceData, swapchain: vk::SwapchainKHR) -> Option<Arc<threaded::Shared>> {
    let m = d.swapchains.lock().ok()?;
    match m.get(&swapchain.as_raw())? {
        Entry::Threaded(t) => Some(t.clone()),
        Entry::Sync(_) => None,
    }
}

pub unsafe extern "system" fn acquire_next_image(
    device: vk::Device,
    swapchain: vk::SwapchainKHR,
    timeout: u64,
    semaphore: vk::Semaphore,
    fence: vk::Fence,
    index: *mut u32,
) -> vk::Result {
    let Some(d) = state::device(key(device)) else {
        return vk::Result::ERROR_DEVICE_LOST;
    };
    match threaded_of(&d, swapchain) {
        Some(t) => threaded::acquire(&t, timeout, semaphore, fence, index),
        None => {
            (d.swap.acquire_next_image_khr)(device, swapchain, timeout, semaphore, fence, index)
        }
    }
}

pub unsafe extern "system" fn acquire_next_image2(
    device: vk::Device,
    info: *const vk::AcquireNextImageInfoKHR<'_>,
    index: *mut u32,
) -> vk::Result {
    let Some(d) = state::device(key(device)) else {
        return vk::Result::ERROR_DEVICE_LOST;
    };
    let i = &*info;
    match threaded_of(&d, i.swapchain) {
        Some(t) => threaded::acquire(&t, i.timeout, i.semaphore, i.fence, index),
        None => (d.swap.acquire_next_image2_khr)(device, info, index),
    }
}

pub unsafe extern "system" fn queue_present(
    queue: vk::Queue,
    pi: *const vk::PresentInfoKHR<'_>,
) -> vk::Result {
    let Some(d) = state::device(key(queue)) else {
        return vk::Result::ERROR_DEVICE_LOST;
    };
    crate::trace::frame_end();
    let next = d.swap.queue_present_khr;
    let p = &*pi;
    let n = p.swapchain_count as usize;
    if n == 0 {
        return next(queue, pi);
    }
    let swapchains = std::slice::from_raw_parts(p.p_swapchains, n);
    let indices = std::slice::from_raw_parts(p.p_image_indices, n);
    let game_waits: &[vk::Semaphore] = if p.wait_semaphore_count == 0 {
        &[]
    } else {
        std::slice::from_raw_parts(p.p_wait_semaphores, p.wait_semaphore_count as usize)
    };

    // Modo threaded (caso comum: um único swapchain).
    let threaded: Vec<Option<Arc<threaded::Shared>>> =
        swapchains.iter().map(|&s| threaded_of(&d, s)).collect();
    if threaded.iter().any(Option::is_some) {
        if threaded.iter().any(Option::is_none) {
            log!("present misturando swapchains threaded e não-threaded: não suportado");
            return vk::Result::ERROR_OUT_OF_DATE_KHR;
        }
        let shared: Vec<Arc<threaded::Shared>> = threaded.into_iter().flatten().collect();
        return threaded::present(&d, queue, game_waits, &shared, indices, p.p_results);
    }

    // Modo sync.
    let family = d.queue_family(queue);
    let mut ours: Vec<vk::Semaphore> = Vec::new();
    {
        let Ok(mut map) = d.swapchains.lock() else {
            return next(queue, pi);
        };
        for (sc, &idx) in swapchains.iter().zip(indices) {
            let Some(Entry::Sync(s)) = map.get_mut(&sc.as_raw()) else {
                continue;
            };
            // Só a primeira submissão consome os semáforos do jogo; as demais
            // ficam ordenadas depois dela na mesma fila.
            let waits = if ours.is_empty() { game_waits } else { &[] };
            match s.blit(&d, queue, family, idx, waits) {
                Ok(sem) => ours.push(sem),
                Err(e) => {
                    log!("blit falhou: {e:?}");
                    if ours.is_empty() {
                        // Nada foi submetido: os semáforos do jogo continuam intactos.
                        drop(map);
                        return next(queue, pi);
                    }
                    return e;
                }
            }
        }
    }
    if ours.is_empty() {
        return next(queue, pi);
    }
    let mut np = *p;
    np.wait_semaphore_count = ours.len() as u32;
    np.p_wait_semaphores = ours.as_ptr();
    next(queue, &np)
}

pub unsafe fn destroy_all(d: &DeviceData) {
    let all: Vec<Entry> = d
        .swapchains
        .lock()
        .map(|mut m| m.drain().map(|(_, s)| s).collect())
        .unwrap_or_default();
    for e in all {
        e.destroy(d);
    }
}
