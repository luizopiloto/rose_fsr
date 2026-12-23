//! Utilidades compartilhadas pelos modos síncrono e com thread.

use crate::state::DeviceData;
use ash::vk::{self, Handle};
use std::ffi::c_void;
use std::time::{Duration, Instant};

pub fn color_range(layers: u32) -> vk::ImageSubresourceRange {
    vk::ImageSubresourceRange {
        aspect_mask: vk::ImageAspectFlags::COLOR,
        base_mip_level: 0,
        level_count: 1,
        base_array_layer: 0,
        layer_count: layers,
    }
}

fn barrier(
    image: vk::Image,
    layers: u32,
    src: vk::AccessFlags,
    dst: vk::AccessFlags,
    old: vk::ImageLayout,
    new: vk::ImageLayout,
) -> vk::ImageMemoryBarrier<'static> {
    vk::ImageMemoryBarrier::default()
        .src_access_mask(src)
        .dst_access_mask(dst)
        .old_layout(old)
        .new_layout(new)
        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .image(image)
        .subresource_range(color_range(layers))
}

/// Grava a cópia proxy -> imagem real. O proxy entra e sai em PRESENT_SRC_KHR
/// (o layout em que o jogo o entrega); a imagem real termina pronta para present.
pub unsafe fn record_copy(
    dev: &ash::Device,
    cmd: vk::CommandBuffer,
    proxy: vk::Image,
    real: vk::Image,
    extent: vk::Extent2D,
    layers: u32,
) -> Result<(), vk::Result> {
    dev.reset_command_buffer(cmd, vk::CommandBufferResetFlags::empty())?;
    dev.begin_command_buffer(
        cmd,
        &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
    )?;

    let pre = [
        barrier(
            proxy,
            layers,
            vk::AccessFlags::MEMORY_WRITE,
            vk::AccessFlags::TRANSFER_READ,
            vk::ImageLayout::PRESENT_SRC_KHR,
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
        ),
        barrier(
            real,
            layers,
            vk::AccessFlags::empty(),
            vk::AccessFlags::TRANSFER_WRITE,
            vk::ImageLayout::UNDEFINED,
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
        ),
    ];
    dev.cmd_pipeline_barrier(
        cmd,
        vk::PipelineStageFlags::ALL_COMMANDS,
        vk::PipelineStageFlags::TRANSFER,
        vk::DependencyFlags::empty(),
        &[],
        &[],
        &pre,
    );

    let sub = vk::ImageSubresourceLayers {
        aspect_mask: vk::ImageAspectFlags::COLOR,
        mip_level: 0,
        base_array_layer: 0,
        layer_count: layers,
    };
    let region = vk::ImageCopy {
        src_subresource: sub,
        src_offset: vk::Offset3D::default(),
        dst_subresource: sub,
        dst_offset: vk::Offset3D::default(),
        extent: vk::Extent3D {
            width: extent.width,
            height: extent.height,
            depth: 1,
        },
    };
    dev.cmd_copy_image(
        cmd,
        proxy,
        vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
        real,
        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
        &[region],
    );

    let post = [
        barrier(
            real,
            layers,
            vk::AccessFlags::TRANSFER_WRITE,
            vk::AccessFlags::empty(),
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            vk::ImageLayout::PRESENT_SRC_KHR,
        ),
        barrier(
            proxy,
            layers,
            vk::AccessFlags::empty(),
            vk::AccessFlags::empty(),
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            vk::ImageLayout::PRESENT_SRC_KHR,
        ),
    ];
    dev.cmd_pipeline_barrier(
        cmd,
        vk::PipelineStageFlags::TRANSFER,
        vk::PipelineStageFlags::BOTTOM_OF_PIPE,
        vk::DependencyFlags::empty(),
        &[],
        &[],
        &post,
    );
    dev.end_command_buffer(cmd)
}

/// Grava (num cmd já iniciado) a cópia de uma imagem nossa (em GENERAL) para a
/// imagem real do swapchain, deixando-a em PRESENT_SRC_KHR.
pub unsafe fn record_copy_general_to_real(
    dev: &ash::Device,
    cmd: vk::CommandBuffer,
    src: vk::Image,
    real: vk::Image,
    extent: vk::Extent2D,
) {
    let mb = [vk::MemoryBarrier::default()
        .src_access_mask(vk::AccessFlags::MEMORY_WRITE)
        .dst_access_mask(vk::AccessFlags::TRANSFER_READ)];
    let pre = [barrier(
        real,
        1,
        vk::AccessFlags::empty(),
        vk::AccessFlags::TRANSFER_WRITE,
        vk::ImageLayout::UNDEFINED,
        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
    )];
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
    dev.cmd_copy_image(
        cmd,
        src,
        vk::ImageLayout::GENERAL,
        real,
        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
        &[vk::ImageCopy {
            src_subresource: sub,
            src_offset: vk::Offset3D::default(),
            dst_subresource: sub,
            dst_offset: vk::Offset3D::default(),
            extent: vk::Extent3D {
                width: extent.width,
                height: extent.height,
                depth: 1,
            },
        }],
    );
    let post = [barrier(
        real,
        1,
        vk::AccessFlags::TRANSFER_WRITE,
        vk::AccessFlags::empty(),
        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
        vk::ImageLayout::PRESENT_SRC_KHR,
    )];
    dev.cmd_pipeline_barrier(
        cmd,
        vk::PipelineStageFlags::TRANSFER,
        vk::PipelineStageFlags::BOTTOM_OF_PIPE,
        vk::DependencyFlags::empty(),
        &[],
        &[],
        &post,
    );
}

/// Command pool + command buffers (com dispatch table do loader preenchida).
pub unsafe fn create_commands(
    d: &DeviceData,
    family: u32,
    n: u32,
) -> Result<(vk::CommandPool, Vec<vk::CommandBuffer>), vk::Result> {
    let dev = &d.fns;
    let pool = dev.create_command_pool(
        &vk::CommandPoolCreateInfo::default()
            .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER)
            .queue_family_index(family),
        None,
    )?;
    let cmds = match dev.allocate_command_buffers(
        &vk::CommandBufferAllocateInfo::default()
            .command_pool(pool)
            .level(vk::CommandBufferLevel::PRIMARY)
            .command_buffer_count(n),
    ) {
        Ok(c) => c,
        Err(e) => {
            dev.destroy_command_pool(pool, None);
            return Err(e);
        }
    };
    // Command buffers são dispatcháveis: o loader precisa preencher a dispatch table.
    if let Some(set) = d.set_loader_data {
        for &c in &cmds {
            let r = set(d.handle, c.as_raw() as usize as *mut c_void);
            if r != vk::Result::SUCCESS {
                dev.free_command_buffers(pool, &cmds);
                dev.destroy_command_pool(pool, None);
                return Err(r);
            }
        }
    }
    Ok((pool, cmds))
}

pub unsafe fn proxy_supported(d: &DeviceData, ci: &vk::SwapchainCreateInfoKHR<'_>) -> bool {
    let bad_flags = vk::SwapchainCreateFlagsKHR::PROTECTED
        | vk::SwapchainCreateFlagsKHR::SPLIT_INSTANCE_BIND_REGIONS;
    if ci.flags.intersects(bad_flags) {
        log!("swapchain com flags {:?}: sem proxy", ci.flags);
        return false;
    }
    let mut caps = vk::SurfaceCapabilitiesKHR::default();
    let r = (d
        .instance
        .surface
        .get_physical_device_surface_capabilities_khr)(
        d.physical, ci.surface, &mut caps
    );
    if r != vk::Result::SUCCESS {
        log!("vkGetPhysicalDeviceSurfaceCapabilitiesKHR falhou: {r:?}");
        return false;
    }
    if !caps
        .supported_usage_flags
        .contains(vk::ImageUsageFlags::TRANSFER_DST)
    {
        log!("superfície não suporta TRANSFER_DST: sem proxy");
        return false;
    }
    true
}

pub unsafe fn surface_present_modes(
    d: &DeviceData,
    surface: vk::SurfaceKHR,
) -> Vec<vk::PresentModeKHR> {
    let f = d
        .instance
        .surface
        .get_physical_device_surface_present_modes_khr;
    let mut n = 0u32;
    if f(d.physical, surface, &mut n, std::ptr::null_mut()) != vk::Result::SUCCESS {
        return Vec::new();
    }
    let mut v = vec![vk::PresentModeKHR::FIFO; n as usize];
    if f(d.physical, surface, &mut n, v.as_mut_ptr()).as_raw() < 0 {
        return Vec::new();
    }
    v.truncate(n as usize);
    v
}

pub unsafe fn surface_supports_family(
    d: &DeviceData,
    surface: vk::SurfaceKHR,
    family: u32,
) -> bool {
    let mut ok = vk::FALSE;
    let r = (d.instance.surface.get_physical_device_surface_support_khr)(
        d.physical, family, surface, &mut ok,
    );
    r == vk::Result::SUCCESS && ok == vk::TRUE
}

/// Encontra um VkImageFormatListCreateInfo na cadeia pNext do swapchain.
unsafe fn find_format_list(ci: &vk::SwapchainCreateInfoKHR<'_>) -> Option<Vec<vk::Format>> {
    let mut p = ci.p_next as *const vk::BaseInStructure<'_>;
    while !p.is_null() {
        if (*p).s_type == vk::StructureType::IMAGE_FORMAT_LIST_CREATE_INFO {
            let l = &*(p as *const vk::ImageFormatListCreateInfo<'_>);
            if l.view_format_count == 0 || l.p_view_formats.is_null() {
                return None;
            }
            return Some(
                std::slice::from_raw_parts(l.p_view_formats, l.view_format_count as usize).to_vec(),
            );
        }
        p = (*p).p_next;
    }
    None
}

pub unsafe fn get_real_images(
    d: &DeviceData,
    swapchain: vk::SwapchainKHR,
) -> Result<Vec<vk::Image>, vk::Result> {
    let mut n = 0u32;
    let r = (d.swap.get_swapchain_images_khr)(d.handle, swapchain, &mut n, std::ptr::null_mut());
    if r != vk::Result::SUCCESS {
        return Err(r);
    }
    let mut v = vec![vk::Image::null(); n as usize];
    let r = (d.swap.get_swapchain_images_khr)(d.handle, swapchain, &mut n, v.as_mut_ptr());
    if r != vk::Result::SUCCESS && r != vk::Result::INCOMPLETE {
        return Err(r);
    }
    v.truncate(n as usize);
    Ok(v)
}

pub type Proxy = (vk::Image, vk::DeviceMemory);

pub unsafe fn destroy_proxies(d: &DeviceData, proxies: &mut Vec<Proxy>) {
    for (img, mem) in proxies.drain(..) {
        crate::capture::unmark_proxy(img);
        d.fns.destroy_image(img, None);
        d.fns.free_memory(mem, None);
    }
}

/// Cria `count` imagens com as mesmas propriedades das imagens do swapchain.
/// `families` com mais de uma família => VK_SHARING_MODE_CONCURRENT.
pub unsafe fn create_proxies(
    d: &DeviceData,
    ci: &vk::SwapchainCreateInfoKHR<'_>,
    count: usize,
    families: &[u32],
) -> Result<Vec<Proxy>, vk::Result> {
    let layers = ci.image_array_layers.max(1);
    let mut flags = vk::ImageCreateFlags::empty();
    if ci
        .flags
        .contains(vk::SwapchainCreateFlagsKHR::MUTABLE_FORMAT)
    {
        flags |= vk::ImageCreateFlags::MUTABLE_FORMAT | vk::ImageCreateFlags::EXTENDED_USAGE;
    }
    let formats = find_format_list(ci);
    let sharing = if families.len() > 1 {
        vk::SharingMode::CONCURRENT
    } else {
        vk::SharingMode::EXCLUSIVE
    };
    let qfi: &[u32] = if families.len() > 1 { families } else { &[] };

    let mut out: Vec<Proxy> = Vec::with_capacity(count);
    for _ in 0..count {
        let mut fmt_list = vk::ImageFormatListCreateInfo::default()
            .view_formats(formats.as_deref().unwrap_or(&[]));
        let mut info = vk::ImageCreateInfo::default()
            .flags(flags)
            .image_type(vk::ImageType::TYPE_2D)
            .format(ci.image_format)
            .extent(vk::Extent3D {
                width: ci.image_extent.width,
                height: ci.image_extent.height,
                depth: 1,
            })
            .mip_levels(1)
            .array_layers(layers)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(ci.image_usage | vk::ImageUsageFlags::TRANSFER_SRC)
            .sharing_mode(sharing)
            .queue_family_indices(qfi)
            .initial_layout(vk::ImageLayout::UNDEFINED);
        if formats.is_some() {
            info = info.push_next(&mut fmt_list);
        }

        let res = (|| {
            let img = d.fns.create_image(&info, None)?;
            let req = d.fns.get_image_memory_requirements(img);
            let Some(mt) =
                d.memory_type(req.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL)
            else {
                d.fns.destroy_image(img, None);
                return Err(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY);
            };
            let mem = match d.fns.allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(req.size)
                    .memory_type_index(mt),
                None,
            ) {
                Ok(m) => m,
                Err(e) => {
                    d.fns.destroy_image(img, None);
                    return Err(e);
                }
            };
            if let Err(e) = d.fns.bind_image_memory(img, mem, 0) {
                d.fns.destroy_image(img, None);
                d.fns.free_memory(mem, None);
                return Err(e);
            }
            Ok((img, mem))
        })();
        match res {
            Ok(p) => {
                crate::trace::mark_proxy(p.0);
                crate::capture::mark_proxy(p.0);
                out.push(p)
            }
            Err(e) => {
                destroy_proxies(d, &mut out);
                return Err(e);
            }
        }
    }
    Ok(out)
}

/// Estatística periódica (a cada 5 s) para o log.
pub struct Stats {
    since: Instant,
    pub game_frames: u32,
    pub presents: u32,
    cpu: Duration,
    cpu_max: Duration,
    /// Tempo de GPU (ms) da análise por quadro do jogo e de cada quadro gerado.
    pub gpu_frame: (f64, u32),
    pub gpu_gen: (f64, u32),
}

impl Stats {
    pub fn new() -> Self {
        Stats {
            since: Instant::now(),
            game_frames: 0,
            presents: 0,
            cpu: Duration::ZERO,
            cpu_max: Duration::ZERO,
            gpu_frame: (0.0, 0),
            gpu_gen: (0.0, 0),
        }
    }

    pub fn cpu(&mut self, t: Duration) {
        self.cpu += t;
        self.cpu_max = self.cpu_max.max(t);
    }

    /// O próximo `tick` vai registrar.
    pub fn due(&self) -> bool {
        self.since.elapsed() >= Duration::from_secs(5)
    }

    /// Registra as estatísticas a cada 5 s; devolve true quando registrou (e zerou).
    pub fn tick(&mut self, label: &str) -> bool {
        let el = self.since.elapsed();
        if el < Duration::from_secs(5) {
            return false;
        }
        let s = el.as_secs_f64();
        let avg = |(sum, n): (f64, u32)| {
            if n == 0 {
                String::from("-")
            } else {
                format!("{:.3}", sum / n as f64)
            }
        };
        log!(
            "{label}: jogo {:.1} fps -> tela {:.1} fps | thread por quadro do jogo (sem as pausas entre apresentações) médio {:.3} ms, máx {:.3} ms | GPU análise {} ms, gerado {} ms",
            self.game_frames as f64 / s,
            self.presents as f64 / s,
            // `cpu` é somado uma vez por quadro do jogo (nos dois modos).
            self.cpu.as_secs_f64() * 1e3 / self.game_frames.max(1) as f64,
            self.cpu_max.as_secs_f64() * 1e3,
            avg(self.gpu_frame),
            avg(self.gpu_gen)
        );
        *self = Stats::new();
        true
    }
}

/// Medidor de tempo de GPU por dispatch, só nos testes (replay com
/// `ROSE_FSR_REPLAY_PROF=1`): um timestamp depois de cada dispatch.
#[cfg(test)]
pub mod prof {
    use ash::vk;
    use std::cell::RefCell;

    pub struct Prof {
        pub pool: vk::QueryPool,
        pub names: Vec<&'static str>,
    }

    pub const MAX: u32 = 512;

    thread_local! {
        pub static P: RefCell<Option<Prof>> = const { RefCell::new(None) };
    }

    /// Zera o pool e grava o timestamp inicial.
    pub unsafe fn begin(dev: &ash::Device, cmd: vk::CommandBuffer) {
        P.with(|p| {
            if let Some(p) = p.borrow_mut().as_mut() {
                p.names.clear();
                dev.cmd_reset_query_pool(cmd, p.pool, 0, MAX);
                dev.cmd_write_timestamp(cmd, vk::PipelineStageFlags::BOTTOM_OF_PIPE, p.pool, 0);
                p.names.push("início");
            }
        });
    }

    pub unsafe fn mark(dev: &ash::Device, cmd: vk::CommandBuffer, name: &'static str) {
        P.with(|p| {
            if let Some(p) = p.borrow_mut().as_mut()
                && (p.names.len() as u32) < MAX
            {
                dev.cmd_write_timestamp(
                    cmd,
                    vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                    p.pool,
                    p.names.len() as u32,
                );
                p.names.push(name);
            }
        });
    }
}
