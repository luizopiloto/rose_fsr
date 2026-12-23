//! Modo threaded (fase 3): apresentação desacoplada do jogo.
//!
//! ```text
//!  jogo (thread dele, fila dele)              camada (thread própria, fila própria)
//!  ─────────────────────────────              ─────────────────────────────────────
//!  vkAcquireNextImageKHR ─► pega proxy livre p
//!      submit(fila própria): espera released[p] → sinaliza sem/fence do jogo
//!  ...renderiza no proxy p...
//!  vkQueuePresentKHR ─► submit(fila do jogo): espera sems do jogo → ready[p]
//!                       envia p ───────────────►  recebe p
//!                                                 para k em 0..mult:
//!                                                   acquire real r
//!                                                   cópia p → r (espera ready[p] na 1ª,
//!                                                     sinaliza released[p] na última)
//!                                                   present r
//!                                                   (espera intervalo/mult entre cópias)
//!                                                 p volta para a lista de livres
//! ```
//!
//! O pool de proxies livres limita quantos quadros o jogo pode adiantar; se a
//! tela for mais lenta que o jogo (FIFO), o acquire do jogo bloqueia, como num
//! swapchain normal. Com `ROSE_FSR_MULT=2` cada quadro é apresentado duas vezes
//! (teste de pacing; na fase 4 a primeira cópia vira o quadro interpolado).

use crate::common::{self, Proxy, Stats};
use crate::interp::Interp;
use crate::state::{self, DeviceData, OwnQueue};
use ash::vk;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Recursos de apresentação em voo (command buffer, fence, semáforo de acquire).
const SLOTS: usize = 3;

struct Slots {
    free: VecDeque<u32>,
    /// released[p] tem um sinal pendente que o próximo acquire de p precisa esperar.
    released_pending: Vec<bool>,
}

struct Frame {
    p: u32,
    at: Instant,
    /// scenes[p] recebeu a cena sem interface deste quadro (modo B).
    scene: bool,
    /// scenes_early[p] recebeu a cena do primeiro resolve (modo cedo).
    early: bool,
    /// scenes_depth[p] recebeu a profundidade da cena.
    depth: bool,
}

/// Command buffers na fila do jogo (cópia da cena no present), um por proxy.
struct GameCmds {
    family: u32,
    pool: vk::CommandPool,
    cmds: Vec<vk::CommandBuffer>,
    /// Cópia da profundidade (criada na primeira vez que ela é encontrada).
    depth: Option<crate::depth::Pipe>,
    depth_failed: bool,
}

pub struct Shared {
    d: Arc<DeviceData>,
    real: vk::SwapchainKHR,
    real_images: Vec<vk::Image>,
    pub proxies: Vec<Proxy>,
    /// Modo B: cópia da cena sem interface, uma por proxy (vazio = desligado).
    scenes: Vec<Proxy>,
    /// Modo cedo: cena sem nomes/partículas/glow, uma por proxy.
    scenes_early: Vec<Proxy>,
    /// Profundidade da cena (R32F), uma por proxy.
    scenes_depth: Vec<crate::depth::DepthImg>,
    format: vk::Format,
    game_cmds: Mutex<Option<GameCmds>>,
    extent: vk::Extent2D,
    layers: u32,
    /// Sinalizado na fila do jogo quando o quadro em p está pronto.
    ready: Vec<vk::Semaphore>,
    /// Sinalizado na fila própria quando terminamos de ler p.
    released: Vec<vk::Semaphore>,
    slots: Mutex<Slots>,
    cv: Condvar,
    /// Pior resultado do swapchain real (pegajoso): SUCCESS, SUBOPTIMAL ou erro.
    status: AtomicI32,
    tx: Mutex<Option<mpsc::Sender<Frame>>>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Shared {
    fn own(&self) -> &OwnQueue {
        // Só existe Shared quando o device tem fila própria.
        self.d.own_queue.as_ref().expect("fila própria")
    }

    unsafe fn submit_own(
        &self,
        submits: &[vk::SubmitInfo<'_>],
        fence: vk::Fence,
    ) -> Result<(), vk::Result> {
        let own = self.own();
        let _g = lock(&own.lock);
        self.d.fns.queue_submit(own.queue, submits, fence)
    }

    fn status(&self) -> vk::Result {
        vk::Result::from_raw(self.status.load(Ordering::Acquire))
    }

    fn set_status(&self, r: vk::Result) {
        if r.as_raw() < 0 {
            self.status.store(r.as_raw(), Ordering::Release);
        } else if r == vk::Result::SUBOPTIMAL_KHR {
            let _ = self.status.compare_exchange(
                vk::Result::SUCCESS.as_raw(),
                r.as_raw(),
                Ordering::AcqRel,
                Ordering::Acquire,
            );
        }
    }

    fn give_back(&self, p: u32, released_pending: bool) {
        let mut g = lock(&self.slots);
        g.released_pending[p as usize] = released_pending;
        g.free.push_back(p);
        drop(g);
        self.cv.notify_all();
    }

    /// Libera p sem apresentar: consome ready[p] (se preciso) e sinaliza released[p].
    unsafe fn finish(&self, p: u32, wait_ready: bool) -> bool {
        let waits: &[vk::Semaphore] = if wait_ready {
            &self.ready[p as usize..=p as usize]
        } else {
            &[]
        };
        let stages = vec![vk::PipelineStageFlags::ALL_COMMANDS; waits.len()];
        let signals = [self.released[p as usize]];
        let submit = vk::SubmitInfo::default()
            .wait_semaphores(waits)
            .wait_dst_stage_mask(&stages)
            .signal_semaphores(&signals);
        match self.submit_own(&[submit], vk::Fence::null()) {
            Ok(()) => true,
            Err(e) => {
                log!("finish({p}) falhou: {e:?}");
                false
            }
        }
    }
}

/// Origem da imagem a apresentar.
#[derive(Clone, Copy)]
enum Src {
    /// O proxy do jogo, direto (sem interpolação).
    Proxy(u32),
    /// Cópia nossa do quadro real atual.
    Current,
    /// Quadro gerado no instante t.
    Generated(f32),
}

/// Recursos que pertencem só à thread de apresentação.
struct Presenter {
    pool: vk::CommandPool,
    /// [0..SLOTS): present; [SLOTS..2*SLOTS): análise (compute).
    cmds: Vec<vk::CommandBuffer>,
    fences: Vec<vk::Fence>,
    cfences: Vec<vk::Fence>,
    acquire: Vec<vk::Semaphore>,
    /// Um por imagem real: cópia -> present.
    present_sems: Vec<vk::Semaphore>,
    slot: usize,
    cslot: usize,
    interp: Option<Interp>,
    /// Timestamps: [0..2*SLOTS) análise, [2*SLOTS..4*SLOTS) quadros gerados.
    queries: vk::QueryPool,
    ts_period_ms: f64,
    ts_written: Vec<bool>,
}

impl Presenter {
    unsafe fn new(
        d: &DeviceData,
        family: u32,
        real_count: usize,
        interp: Option<Interp>,
    ) -> Result<Self, vk::Result> {
        let (pool, cmds) = common::create_commands(d, family, 2 * SLOTS as u32)?;
        let mut pr = Presenter {
            pool,
            cmds,
            fences: Vec::new(),
            cfences: Vec::new(),
            acquire: Vec::new(),
            present_sems: Vec::new(),
            slot: 0,
            cslot: 0,
            interp,
            queries: vk::QueryPool::null(),
            ts_period_ms: 0.0,
            ts_written: vec![false; 4 * SLOTS],
        };
        let res = (|| {
            for _ in 0..SLOTS {
                for v in [&mut pr.fences, &mut pr.cfences] {
                    v.push(d.fns.create_fence(
                        &vk::FenceCreateInfo::default().flags(vk::FenceCreateFlags::SIGNALED),
                        None,
                    )?);
                }
                pr.acquire.push(
                    d.fns
                        .create_semaphore(&vk::SemaphoreCreateInfo::default(), None)?,
                );
            }
            for _ in 0..real_count {
                pr.present_sems.push(
                    d.fns
                        .create_semaphore(&vk::SemaphoreCreateInfo::default(), None)?,
                );
            }
            let inst = &d.instance.fns;
            let bits = inst
                .get_physical_device_queue_family_properties(d.physical)
                .get(family as usize)
                .map_or(0, |p| p.timestamp_valid_bits);
            if bits > 0 && pr.interp.is_some() {
                pr.ts_period_ms = inst
                    .get_physical_device_properties(d.physical)
                    .limits
                    .timestamp_period as f64
                    / 1e6;
                pr.queries = d.fns.create_query_pool(
                    &vk::QueryPoolCreateInfo::default()
                        .query_type(vk::QueryType::TIMESTAMP)
                        .query_count(4 * SLOTS as u32),
                    None,
                )?;
            }
            Ok(())
        })();
        if let Err(e) = res {
            pr.destroy(d);
            return Err(e);
        }
        Ok(pr)
    }

    unsafe fn destroy(&mut self, d: &DeviceData) {
        let dev = &d.fns;
        if let Some(mut i) = self.interp.take() {
            i.destroy(d);
        }
        if self.queries != vk::QueryPool::null() {
            dev.destroy_query_pool(self.queries, None);
            self.queries = vk::QueryPool::null();
        }
        for s in self.acquire.drain(..).chain(self.present_sems.drain(..)) {
            dev.destroy_semaphore(s, None);
        }
        for f in self.fences.drain(..).chain(self.cfences.drain(..)) {
            dev.destroy_fence(f, None);
        }
        if !self.cmds.is_empty() {
            dev.free_command_buffers(self.pool, &self.cmds);
            self.cmds.clear();
        }
        dev.destroy_command_pool(self.pool, None);
    }

    /// Lê (sem esperar) o par de timestamps `q`; devolve ms.
    unsafe fn take_ts(&mut self, d: &DeviceData, q: usize) -> Option<f64> {
        if self.queries == vk::QueryPool::null() || !self.ts_written[q] {
            return None;
        }
        self.ts_written[q] = false;
        let mut v = [0u64; 2];
        d.fns
            .get_query_pool_results(
                self.queries,
                q as u32,
                &mut v,
                vk::QueryResultFlags::TYPE_64,
            )
            .ok()?;
        Some(v[1].wrapping_sub(v[0]) as f64 * self.ts_period_ms)
    }

    unsafe fn ts_begin(&mut self, dev: &ash::Device, cmd: vk::CommandBuffer, q: usize) {
        if self.queries == vk::QueryPool::null() {
            return;
        }
        dev.cmd_reset_query_pool(cmd, self.queries, q as u32, 2);
        dev.cmd_write_timestamp(
            cmd,
            vk::PipelineStageFlags::TOP_OF_PIPE,
            self.queries,
            q as u32,
        );
    }

    unsafe fn ts_end(&mut self, dev: &ash::Device, cmd: vk::CommandBuffer, q: usize) {
        if self.queries == vk::QueryPool::null() {
            return;
        }
        dev.cmd_write_timestamp(
            cmd,
            vk::PipelineStageFlags::BOTTOM_OF_PIPE,
            self.queries,
            q as u32 + 1,
        );
        self.ts_written[q] = true;
    }

    /// Análise do quadro novo (cópia para o histórico, pirâmide, movimento).
    /// Consome ready[p] e sinaliza released[p]: o proxy volta cedo para o jogo.
    unsafe fn analyze(
        &mut self,
        sh: &Shared,
        p: u32,
        scene: bool,
        early: bool,
        depth: bool,
        stats: &mut Stats,
    ) -> Result<(), vk::Result> {
        let d = &*sh.d;
        let dev = &d.fns;
        let s = self.cslot;
        self.cslot = (s + 1) % SLOTS;
        let (cmd, fence, q) = (self.cmds[SLOTS + s], self.cfences[s], 2 * s);
        dev.wait_for_fences(&[fence], true, u64::MAX)?;
        if let Some(ms) = self.take_ts(d, q) {
            stats.gpu_frame.0 += ms;
            stats.gpu_frame.1 += 1;
        }
        dev.reset_command_buffer(cmd, vk::CommandBufferResetFlags::empty())?;
        dev.begin_command_buffer(
            cmd,
            &vk::CommandBufferBeginInfo::default()
                .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
        )?;
        self.ts_begin(dev, cmd, q);
        let interp = self
            .interp
            .as_mut()
            .ok_or(vk::Result::ERROR_INITIALIZATION_FAILED)?;
        let scene_img = if scene {
            sh.scenes.get(p as usize).map(|s| s.0)
        } else {
            None
        };
        let early_img = if scene && early {
            sh.scenes_early.get(p as usize).map(|s| s.0)
        } else {
            None
        };
        let depth_img = if scene && depth {
            sh.scenes_depth.get(p as usize).map(|z| z.image)
        } else {
            None
        };
        interp.record_frame(
            dev,
            cmd,
            sh.proxies[p as usize].0,
            scene_img,
            early_img,
            depth_img,
        );
        self.ts_end(dev, cmd, q);
        dev.end_command_buffer(cmd)?;
        dev.reset_fences(&[fence])?;

        let waits = [sh.ready[p as usize]];
        let stages = [vk::PipelineStageFlags::TRANSFER];
        let signals = [sh.released[p as usize]];
        let cmds = [cmd];
        let submit = vk::SubmitInfo::default()
            .wait_semaphores(&waits)
            .wait_dst_stage_mask(&stages)
            .command_buffers(&cmds)
            .signal_semaphores(&signals);
        sh.submit_own(&[submit], fence)
    }

    /// Adquire uma imagem real, grava nela a origem `src` e apresenta.
    /// Em caso de erro nada foi submetido (ready/released continuam como estavam).
    unsafe fn present(
        &mut self,
        sh: &Shared,
        src: Src,
        wait_ready: bool,
        signal_released: bool,
        stats: &mut Stats,
    ) -> Result<(), vk::Result> {
        let d = &*sh.d;
        let dev = &d.fns;
        let s = self.slot;
        self.slot = (s + 1) % SLOTS;
        let (cmd, fence, q) = (self.cmds[s], self.fences[s], 2 * SLOTS + 2 * s);
        dev.wait_for_fences(&[fence], true, u64::MAX)?;
        if let Some(ms) = self.take_ts(d, q) {
            stats.gpu_gen.0 += ms;
            stats.gpu_gen.1 += 1;
        }

        let mut r = 0u32;
        let res = (d.swap.acquire_next_image_khr)(
            d.handle,
            sh.real,
            1_000_000_000,
            self.acquire[s],
            vk::Fence::null(),
            &mut r,
        );
        match res {
            vk::Result::SUCCESS => {}
            vk::Result::SUBOPTIMAL_KHR => sh.set_status(res),
            e => {
                sh.set_status(e);
                return Err(e);
            }
        }
        let ri = r as usize;
        let real = sh.real_images[ri];
        // Se a gravação falhar, o semáforo de acquire fica sinalizado sem espera;
        // só acontece sem memória, e aí o device já está perdido na prática.
        match src {
            Src::Proxy(p) => common::record_copy(
                dev,
                cmd,
                sh.proxies[p as usize].0,
                real,
                sh.extent,
                sh.layers,
            )?,
            Src::Current | Src::Generated(_) => {
                let interp = self
                    .interp
                    .as_ref()
                    .ok_or(vk::Result::ERROR_INITIALIZATION_FAILED)?;
                let (img, gen_t) = match src {
                    Src::Generated(t) => (interp.output(), Some(t)),
                    _ => (interp.current_final(), None),
                };
                dev.reset_command_buffer(cmd, vk::CommandBufferResetFlags::empty())?;
                dev.begin_command_buffer(
                    cmd,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )?;
                if let Some(t) = gen_t {
                    self.ts_begin(dev, cmd, q);
                    // `interp` foi emprestado de self; reempresta após o ts_begin.
                    let interp = self
                        .interp
                        .as_ref()
                        .ok_or(vk::Result::ERROR_INITIALIZATION_FAILED)?;
                    interp.record_interp(dev, cmd, t);
                }
                common::record_copy_general_to_real(dev, cmd, img, real, sh.extent);
                if gen_t.is_some() {
                    self.ts_end(dev, cmd, q);
                }
                dev.end_command_buffer(cmd)?;
            }
        }
        dev.reset_fences(&[fence])?;

        let mut waits = vec![self.acquire[s]];
        let mut stages = vec![vk::PipelineStageFlags::ALL_COMMANDS];
        if wait_ready && let Src::Proxy(p) = src {
            waits.push(sh.ready[p as usize]);
            stages.push(vk::PipelineStageFlags::TRANSFER);
        }
        let mut signals = vec![self.present_sems[ri]];
        if signal_released && let Src::Proxy(p) = src {
            signals.push(sh.released[p as usize]);
        }
        let cmds = [cmd];
        let submit = vk::SubmitInfo::default()
            .wait_semaphores(&waits)
            .wait_dst_stage_mask(&stages)
            .command_buffers(&cmds)
            .signal_semaphores(&signals);
        sh.submit_own(&[submit], fence)?;

        let present_waits = [self.present_sems[ri]];
        let swapchains = [sh.real];
        let indices = [r];
        let info = vk::PresentInfoKHR::default()
            .wait_semaphores(&present_waits)
            .swapchains(&swapchains)
            .image_indices(&indices);
        let own = sh.own();
        let pres = {
            let _g = lock(&own.lock);
            (d.swap.queue_present_khr)(own.queue, &info)
        };
        // A submissão já aconteceu: mesmo com erro no present, ready/released foram tratados.
        sh.set_status(pres);
        Ok(())
    }
}

fn run(sh: Arc<Shared>, mut pr: Presenter, rx: mpsc::Receiver<Frame>) {
    let mult = state::config().mult;
    let mut interval = Duration::from_micros(16_667);
    let mut last_at: Option<Instant> = None;
    let mut stats = Stats::new();
    let mut errors = 0u32;
    let mode = match (pr.interp.is_some(), sh.scenes.is_empty()) {
        (false, _) => "duplicado",
        (true, true) => "interpolado",
        (true, false) => "interpolado (modo B)",
    };
    let mut scene_frames = 0u32;
    let mut early_frames = 0u32;
    let mut cam_label = String::new();
    // Aviso único quando o multiplicador segura o jogo abaixo de ~50 fps.
    let mut slow_since: Option<Instant> = None;
    let mut slow_warned = false;
    let mut generated = 0u64;
    let mut dump_trigger = crate::dump::Trigger::default();
    // Depois de um dump, o quadro real seguinte também é salvo ("-next"):
    // interpolar entre o anterior e o seguinte e comparar com o do meio dá
    // uma medida objetiva da interpolação com cenas reais (replay offline).
    let mut dump_next: Option<std::path::PathBuf> = None;

    while let Ok(f) = rx.recv() {
        let t0 = Instant::now();
        let mut slept = Duration::ZERO;
        if let Some(l) = last_at {
            let dt = f.at.saturating_duration_since(l);
            if dt < Duration::from_millis(250) {
                interval = interval.mul_f64(0.9) + dt.mul_f64(0.1);
            } else if let Some(i) = pr.interp.as_mut() {
                // Pausa longa (carregamento, janela minimizada): não interpola com quadro velho.
                i.reset();
            }
        }
        last_at = Some(f.at);
        stats.game_frames += 1;
        scene_frames += f.scene as u32;
        early_frames += (f.scene && f.early) as u32;

        // Com interpolação, o proxy é copiado para o histórico e devolvido logo.
        let mut ready_pending = true;
        let mut released_signaled = false;
        let mut analyzed = false;
        if sh.status().as_raw() >= 0 && pr.interp.is_some() {
            // SAFETY: recursos válidos enquanto a thread roda (destroy faz join antes).
            match unsafe { pr.analyze(&sh, f.p, f.scene, f.early, f.depth, &mut stats) } {
                Ok(()) => {
                    ready_pending = false;
                    released_signaled = true;
                    analyzed = true;
                }
                Err(e) => {
                    errors += 1;
                    if errors <= 5 {
                        log!("análise falhou: {e:?}");
                    }
                }
            }
        }
        let have_prev = analyzed && pr.interp.as_ref().is_some_and(Interp::has_prev);

        if sh.status().as_raw() >= 0 && (analyzed || pr.interp.is_none()) {
            for k in 0..mult {
                let last = k + 1 == mult;
                let src = if !analyzed {
                    Src::Proxy(f.p)
                } else if last || !have_prev {
                    Src::Current
                } else {
                    Src::Generated((k + 1) as f32 / mult as f32)
                };
                // SAFETY: idem.
                match unsafe { pr.present(&sh, src, ready_pending, last, &mut stats) } {
                    Ok(()) => {
                        if let Src::Proxy(_) = src {
                            ready_pending = false;
                            released_signaled = last;
                        }
                        stats.presents += 1;
                    }
                    Err(e) => {
                        errors += 1;
                        if errors <= 5 {
                            log!("present (thread) falhou: {e:?}");
                        }
                        break;
                    }
                }
                if !last {
                    // Distribui as apresentações dentro do intervalo do jogo.
                    let target = t0 + interval.mul_f64((k + 1) as f64 / mult as f64);
                    let now = Instant::now();
                    if target > now {
                        std::thread::sleep(target - now);
                        slept += target - now;
                    }
                }
            }
        }
        if analyzed && have_prev && mult > 1 {
            generated += 1;
            if let Some(prefix) = dump_next.take()
                && let Some(i) = pr.interp.as_ref()
            {
                let (ext, swap, variant) = i.describe();
                let own = sh.own();
                let mut imgs = vec![(i.current(), "8-next")];
                if let Some([_, ec, _, _]) = i.early_images() {
                    imgs.push((ec, "9-early-next"));
                }
                if let Some([_, zc]) = i.depth_images() {
                    imgs.push((zc, "10-depth-next"));
                }
                let r = unsafe {
                    crate::dump::dump(
                        &sh.d, own.queue, &own.lock, own.family, &imgs, prefix, ext, swap, variant,
                    )
                };
                if let Err(e) = r {
                    log!("dump falhou: {e:?}");
                }
            } else if let Some(prefix) = dump_trigger.check(generated)
                && let Some(i) = pr.interp.as_ref()
            {
                let (ext, swap, variant) = i.describe();
                let own = sh.own();
                let mut imgs = vec![
                    (i.previous(), "0-prev"),
                    (i.output(), "1-gen"),
                    (i.current(), "2-cur"),
                ];
                if let Some(ui) = i.ui() {
                    imgs.push((ui, "3-ui"));
                }
                if let Some([ep, ec, _, _]) = i.early_images() {
                    imgs.push((ep, "4-early-prev"));
                    imgs.push((ec, "5-early-cur"));
                }
                if let Some([zp, zc]) = i.depth_images() {
                    imgs.push((zp, "6-depth-prev"));
                    imgs.push((zc, "7-depth-cur"));
                }
                let r = unsafe {
                    crate::dump::dump(
                        &sh.d,
                        own.queue,
                        &own.lock,
                        own.family,
                        &imgs,
                        prefix.clone(),
                        ext,
                        swap,
                        variant,
                    )
                };
                match r {
                    Err(e) => log!("dump falhou: {e:?}"),
                    Ok(_) => dump_next = Some(prefix),
                }
            }
        }
        if analyzed && let Some(i) = pr.interp.as_mut() {
            i.advance();
        }
        let pending = released_signaled || unsafe { sh.finish(f.p, ready_pending) };
        sh.give_back(f.p, pending);

        stats.cpu(t0.elapsed().saturating_sub(slept));
        if cam_label.is_empty()
            && stats.due()
            && let Some((n, v, frac, src)) = pr.interp.as_mut().and_then(|i| i.cam_stats())
        {
            cam_label = format!(
                " | câmera em {v}/{n} quadros (concordância {:.0}%, prevista: anterior {} global {} parada {})",
                frac * 100.0,
                src[1],
                src[2],
                src[0]
            );
        }
        if mult > 2 && !slow_warned {
            if interval > Duration::from_millis(20) {
                let since = *slow_since.get_or_insert_with(Instant::now);
                if since.elapsed() > Duration::from_secs(10) {
                    slow_warned = true;
                    let game = 1.0 / interval.as_secs_f64();
                    log!(
                        "aviso: com x{mult} o jogo está limitado a ~{game:.0} fps (tela ~{:.0} Hz / {mult}); \
                         movimento maior entre quadros reais e {} de cada {mult} quadros gerados \
                         aumentam os artefatos. Use um ROSE_FSR_MULT menor.",
                        game * mult as f64,
                        mult - 1
                    );
                }
            } else {
                slow_since = None;
            }
        }
        if stats.due() {
            let label = format!(
                "{}x{} x{mult} {mode} intervalo {:.2} ms{}{}",
                sh.extent.width,
                sh.extent.height,
                interval.as_secs_f64() * 1e3,
                if sh.scenes.is_empty() {
                    String::new()
                } else {
                    format!(" | cena sem HUD em {scene_frames} quadros, cedo em {early_frames}")
                },
                cam_label
            );
            stats.tick(&label);
            cam_label.clear();
            scene_frames = 0;
            early_frames = 0;
        }
    }

    // Encerramento: espera a fila própria e libera os recursos da thread.
    unsafe {
        let own = sh.own();
        {
            let _g = lock(&own.lock);
            let _ = sh.d.fns.queue_wait_idle(own.queue);
        }
        pr.destroy(&sh.d);
    }
}

// ---------------------------------------------------------------------------
// Lado do jogo
// ---------------------------------------------------------------------------

pub unsafe fn create(
    d: &Arc<DeviceData>,
    ci: &vk::SwapchainCreateInfoKHR<'_>,
    alloc: *const vk::AllocationCallbacks<'_>,
    out: *mut vk::SwapchainKHR,
) -> Result<Arc<Shared>, vk::Result> {
    let own = d
        .own_queue
        .as_ref()
        .ok_or(vk::Result::ERROR_INITIALIZATION_FAILED)?;
    let cfg = state::config();

    let modes = common::surface_present_modes(d, ci.surface);
    let wanted = cfg.present_mode.unwrap_or(ci.present_mode);
    let mode = if modes.contains(&wanted) {
        wanted
    } else {
        vk::PresentModeKHR::FIFO
    };

    // O swapchain real só é tocado pela fila própria.
    let mut mci = *ci;
    mci.image_usage |= vk::ImageUsageFlags::TRANSFER_DST;
    mci.image_sharing_mode = vk::SharingMode::EXCLUSIVE;
    mci.queue_family_index_count = 0;
    mci.p_queue_family_indices = std::ptr::null();
    mci.present_mode = mode;
    let r = (d.swap.create_swapchain_khr)(d.handle, &mci, alloc, out);
    if r != vk::Result::SUCCESS {
        log!("vkCreateSwapchainKHR (threaded) falhou: {r:?}");
        return Err(r);
    }
    let real = *out;

    let built = (|| -> Result<Arc<Shared>, vk::Result> {
        let real_images = common::get_real_images(d, real)?;
        let k = if cfg.proxies > 0 {
            cfg.proxies as usize
        } else {
            real_images.len()
        }
        .max(2);

        // Proxies compartilhados entre as filas gráficas/compute do jogo e a nossa.
        let props = d
            .instance
            .fns
            .get_physical_device_queue_family_properties(d.physical);
        let mut families: Vec<u32> = d
            .game_families
            .iter()
            .copied()
            .filter(|&f| {
                props.get(f as usize).is_some_and(|p| {
                    p.queue_flags
                        .intersects(vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE)
                })
            })
            .chain(std::iter::once(own.family))
            .collect();
        families.sort_unstable();
        families.dedup();

        let sh_layers = ci.image_array_layers.max(1);
        let mut proxies = common::create_proxies(d, ci, k, &families)?;
        let mut sems: Vec<vk::Semaphore> = Vec::new();
        let res = (|| {
            for _ in 0..2 * k {
                sems.push(
                    d.fns
                        .create_semaphore(&vk::SemaphoreCreateInfo::default(), None)?,
                );
            }
            let interp = if cfg.mult > 1 && cfg.fg && sh_layers == 1 {
                match Interp::new(d, ci.image_format, ci.image_extent, cfg.debug) {
                    Ok(i) => i,
                    Err(e) => {
                        log!("interpolação indisponível ({e:?}); duplicando quadros");
                        None
                    }
                }
            } else {
                None
            };
            // Modo B: imagens para a cena sem interface (só faz sentido interpolando).
            let scenes = if interp.is_some() && crate::capture::enabled() {
                let mut sci = *ci;
                sci.image_usage |=
                    vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::TRANSFER_SRC;
                match common::create_proxies(d, &sci, k, &families) {
                    Ok(v) => v,
                    Err(e) => {
                        log!("modo B indisponível ({e:?})");
                        Vec::new()
                    }
                }
            } else {
                Vec::new()
            };
            let scenes_early =
                if !scenes.is_empty() && crate::capture::mode() == crate::capture::Mode::Early {
                    let mut sci = *ci;
                    sci.image_usage |=
                        vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::TRANSFER_SRC;
                    common::create_proxies(d, &sci, k, &families).unwrap_or_else(|e| {
                        log!("modo cedo indisponível ({e:?})");
                        Vec::new()
                    })
                } else {
                    Vec::new()
                };
            let scenes_depth = if !scenes.is_empty() && crate::depth::enabled() {
                crate::depth::create_images(d, ci.image_extent, k, &families).unwrap_or_else(|e| {
                    log!("profundidade indisponível ({e:?})");
                    Vec::new()
                })
            } else {
                Vec::new()
            };
            match Presenter::new(d, own.family, real_images.len(), interp) {
                Ok(p) => Ok((p, scenes, scenes_early, scenes_depth)),
                Err(e) => {
                    let (mut scenes, mut scenes_early, mut scenes_depth) =
                        (scenes, scenes_early, scenes_depth);
                    common::destroy_proxies(d, &mut scenes);
                    common::destroy_proxies(d, &mut scenes_early);
                    crate::depth::destroy_images(d, &mut scenes_depth);
                    Err(e)
                }
            }
        })();
        let (presenter, scenes, scenes_early, scenes_depth) = match res {
            Ok(p) => p,
            Err(e) => {
                for s in sems {
                    d.fns.destroy_semaphore(s, None);
                }
                common::destroy_proxies(d, &mut proxies);
                return Err(e);
            }
        };
        let released = sems.split_off(k);
        let ready = sems;

        let (tx, rx) = mpsc::channel();
        let sh = Arc::new(Shared {
            d: d.clone(),
            real,
            real_images,
            proxies,
            scenes,
            scenes_early,
            scenes_depth,
            format: ci.image_format,
            game_cmds: Mutex::new(None),
            extent: ci.image_extent,
            layers: ci.image_array_layers.max(1),
            ready,
            released,
            slots: Mutex::new(Slots {
                free: (0..k as u32).collect(),
                released_pending: vec![false; k],
            }),
            cv: Condvar::new(),
            status: AtomicI32::new(vk::Result::SUCCESS.as_raw()),
            tx: Mutex::new(Some(tx)),
            thread: Mutex::new(None),
        });
        let sh2 = sh.clone();
        let handle = std::thread::Builder::new()
            .name("rose-fsr-present".into())
            .spawn(move || run(sh2, presenter, rx))
            .map_err(|_| vk::Result::ERROR_INITIALIZATION_FAILED)?;
        *lock(&sh.thread) = Some(handle);

        log!(
            "proxy swapchain (threaded): {} proxies, {} imagens reais, present {:?} (jogo pediu {:?}), \
             fila própria família {}, proxies compartilhados com {:?}, mult x{}, modo B {}",
            k,
            sh.real_images.len(),
            mode,
            ci.present_mode,
            own.family,
            families,
            cfg.mult,
            if sh.scenes.is_empty() {
                "desligado"
            } else {
                "ligado"
            }
        );
        Ok(sh)
    })();

    match built {
        Ok(sh) => Ok(sh),
        Err(e) => {
            log!("falha ao montar o modo threaded: {e:?}");
            (d.swap.destroy_swapchain_khr)(d.handle, real, alloc);
            *out = vk::SwapchainKHR::null();
            Err(e)
        }
    }
}

pub unsafe fn destroy(sh: &Arc<Shared>) {
    // Fecha o canal: a thread processa o que restou, espera a fila e sai.
    drop(lock(&sh.tx).take());
    if let Some(h) = lock(&sh.thread).take() {
        let _ = h.join();
    }
    let d = &sh.d;
    for &s in sh.ready.iter().chain(sh.released.iter()) {
        d.fns.destroy_semaphore(s, None);
    }
    for &(img, mem) in sh
        .proxies
        .iter()
        .chain(sh.scenes.iter())
        .chain(sh.scenes_early.iter())
    {
        crate::capture::unmark_proxy(img);
        d.fns.destroy_image(img, None);
        d.fns.free_memory(mem, None);
    }
    if let Some(mut g) = lock(&sh.game_cmds).take() {
        // Os cmds da fila do jogo terminam antes de ready[p]; a thread já esperou todos.
        d.fns.free_command_buffers(g.pool, &g.cmds);
        d.fns.destroy_command_pool(g.pool, None);
        if let Some(mut p) = g.depth.take() {
            p.destroy(d);
        }
    }
    // Shared é destruído só aqui, depois da thread; ninguém mais usa as imagens.
    crate::depth::destroy_all(d, &sh.scenes_depth);
    log!(
        "swapchain (threaded) destruído, status final {:?}",
        sh.status()
    );
}

pub unsafe fn acquire(
    sh: &Shared,
    timeout: u64,
    semaphore: vk::Semaphore,
    fence: vk::Fence,
    index: *mut u32,
) -> vk::Result {
    let st = sh.status();
    if st.as_raw() < 0 {
        return st;
    }
    let deadline = (timeout != u64::MAX).then(|| Instant::now() + Duration::from_nanos(timeout));
    let mut g = lock(&sh.slots);
    let p = loop {
        if let Some(p) = g.free.pop_front() {
            break p;
        }
        let st = sh.status();
        if st.as_raw() < 0 {
            return st;
        }
        if timeout == 0 {
            return vk::Result::NOT_READY;
        }
        let wait = match deadline {
            Some(dl) => {
                let now = Instant::now();
                if now >= dl {
                    return vk::Result::TIMEOUT;
                }
                (dl - now).min(Duration::from_millis(100))
            }
            None => Duration::from_millis(100),
        };
        g = sh
            .cv
            .wait_timeout(g, wait)
            .unwrap_or_else(|e| e.into_inner())
            .0;
    };
    let pending = std::mem::replace(&mut g.released_pending[p as usize], false);
    drop(g);

    // GPU: espera terminarmos de ler o proxy e sinaliza o semáforo/fence do jogo.
    if pending || semaphore != vk::Semaphore::null() || fence != vk::Fence::null() {
        let waits: Vec<vk::Semaphore> = if pending {
            vec![sh.released[p as usize]]
        } else {
            vec![]
        };
        let stages = vec![vk::PipelineStageFlags::ALL_COMMANDS; waits.len()];
        let signals: Vec<vk::Semaphore> = if semaphore != vk::Semaphore::null() {
            vec![semaphore]
        } else {
            vec![]
        };
        let submit = vk::SubmitInfo::default()
            .wait_semaphores(&waits)
            .wait_dst_stage_mask(&stages)
            .signal_semaphores(&signals);
        if let Err(e) = sh.submit_own(&[submit], fence) {
            log!("acquire: submit falhou: {e:?}");
            sh.give_back(p, pending);
            return e;
        }
    }
    *index = p;
    if sh.status() == vk::Result::SUBOPTIMAL_KHR {
        vk::Result::SUBOPTIMAL_KHR
    } else {
        vk::Result::SUCCESS
    }
}

pub unsafe fn present(
    d: &DeviceData,
    queue: vk::Queue,
    game_waits: &[vk::Semaphore],
    shared: &[Arc<Shared>],
    indices: &[u32],
    results: *mut vk::Result,
) -> vk::Result {
    let mut signals = Vec::with_capacity(shared.len());
    for (sh, &i) in shared.iter().zip(indices) {
        let Some(&s) = sh.ready.get(i as usize) else {
            log!("present com índice inválido {i}");
            return vk::Result::ERROR_OUT_OF_DATE_KHR;
        };
        signals.push(s);
    }
    // Modo B: copia a cena sem interface (ainda intacta na fila do jogo) para scenes[p].
    let found = crate::capture::take();
    let mut cmds: Vec<vk::CommandBuffer> = Vec::new();
    let mut with_scene = vec![(false, false, false); shared.len()];
    if let Some(f) = found {
        let family = d.queue_family(queue);
        for (n, (sh, &i)) in shared.iter().zip(indices).enumerate() {
            if sh.scenes.is_empty()
                || f.w != sh.extent.width
                || f.h != sh.extent.height
                || f.scene_layout == vk::ImageLayout::UNDEFINED
            {
                continue;
            }
            match record_game_copy(d, sh, family, i, &f) {
                Ok((c, early, depth)) => {
                    cmds.push(c);
                    with_scene[n] = (true, early, depth);
                }
                Err(e) => log!("modo B: cópia da cena falhou: {e:?}"),
            }
        }
    }
    // Estamos dentro do vkQueuePresentKHR do jogo: a fila dele é nossa neste instante.
    let stages = vec![vk::PipelineStageFlags::ALL_COMMANDS; game_waits.len()];
    let submit = vk::SubmitInfo::default()
        .wait_semaphores(game_waits)
        .wait_dst_stage_mask(&stages)
        .command_buffers(&cmds)
        .signal_semaphores(&signals);
    if let Err(e) = d.fns.queue_submit(queue, &[submit], vk::Fence::null()) {
        log!("present: submit na fila do jogo falhou: {e:?}");
        return e;
    }

    let now = Instant::now();
    let mut worst = vk::Result::SUCCESS;
    for (n, (sh, &i)) in shared.iter().zip(indices).enumerate() {
        if let Some(tx) = lock(&sh.tx).as_ref() {
            let _ = tx.send(Frame {
                p: i,
                at: now,
                scene: with_scene[n].0,
                early: with_scene[n].1,
                depth: with_scene[n].2,
            });
        }
        let st = sh.status();
        if !results.is_null() {
            *results.add(n) = st;
        }
        if st.as_raw() < 0 || (worst == vk::Result::SUCCESS && st != vk::Result::SUCCESS) {
            worst = st;
        }
    }
    worst
}

/// Grava no cmd do proxy `p` (fila do jogo) a cópia da cena para scenes[p].
/// O cmd anterior de p já terminou: ele precede ready[p], que a thread de
/// apresentação espera antes de devolver p ao jogo.
unsafe fn record_game_copy(
    d: &DeviceData,
    sh: &Shared,
    family: u32,
    p: u32,
    f: &crate::capture::Found,
) -> Result<(vk::CommandBuffer, bool, bool), vk::Result> {
    let mut g = lock(&sh.game_cmds);
    if g.as_ref().is_some_and(|g| g.family != family) {
        return Err(vk::Result::ERROR_FEATURE_NOT_PRESENT);
    }
    if g.is_none() {
        let (pool, cmds) = common::create_commands(d, family, sh.proxies.len() as u32)?;
        *g = Some(GameCmds {
            family,
            pool,
            cmds,
            depth: None,
            depth_failed: false,
        });
    }
    let g = g.as_mut().expect("criado acima");
    let cmd = g.cmds[p as usize];
    let dev = &d.fns;
    dev.reset_command_buffer(cmd, vk::CommandBufferResetFlags::empty())?;
    dev.begin_command_buffer(
        cmd,
        &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
    )?;
    crate::capture::record_scene_copy(dev, cmd, f, sh.scenes[p as usize].0, sh.format);
    let early = match (f.early, sh.scenes_early.get(p as usize)) {
        (Some(e), Some(dst)) => {
            let fe = crate::capture::Found {
                scene: e,
                scene_layout: vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                ..*f
            };
            crate::capture::record_scene_copy(dev, cmd, &fe, dst.0, sh.format);
            true
        }
        _ => false,
    };
    let depth = record_depth(d, g, cmd, f, sh, p as usize);
    dev.end_command_buffer(cmd)?;
    Ok((cmd, early, depth))
}

/// Cópia da profundidade da cena para scenes_depth[p], se possível.
unsafe fn record_depth(
    d: &DeviceData,
    g: &mut GameCmds,
    cmd: vk::CommandBuffer,
    f: &crate::capture::Found,
    sh: &Shared,
    p: usize,
) -> bool {
    let Some(dst) = sh.scenes_depth.get(p) else {
        return false;
    };
    if f.depth.is_none() || f.depth_layout == vk::ImageLayout::UNDEFINED || g.depth_failed {
        return false;
    }
    if !f.depth_sampled {
        g.depth_failed = true;
        log!(
            "profundidade: a imagem do jogo não pode ser lida em shader (sem SAMPLED); seguindo sem ela"
        );
        return false;
    }
    if g.depth
        .as_ref()
        .is_some_and(|pp| pp.samples() != f.depth_samples)
    {
        // Mudou o MSAA (opção do jogo): a pipeline antiga pode estar em uso.
        let _ = d.wait_idle();
        if let Some(mut old) = g.depth.take() {
            old.destroy(d);
        }
    }
    if g.depth.is_none() {
        match crate::depth::Pipe::new(d, f.depth_samples, sh.proxies.len()) {
            Ok(pp) => {
                log!(
                    "profundidade: copiando {:?} {:?} ({}x{}) da cena para o quadro gerado",
                    f.depth_format,
                    f.depth_samples,
                    f.w,
                    f.h
                );
                g.depth = Some(pp);
            }
            Err(e) => {
                g.depth_failed = true;
                log!("profundidade: pipeline falhou ({e:?}); seguindo sem ela");
                return false;
            }
        }
    }
    let Some(view) = crate::capture::depth_view(d, f) else {
        return false;
    };
    let pp = g.depth.as_mut().expect("criada acima");
    pp.record(d, cmd, f, view, dst, p);
    true
}
