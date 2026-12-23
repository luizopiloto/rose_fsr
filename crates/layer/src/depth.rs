//! Profundidade da cena do jogo para o quadro gerado.
//!
//! No `vkQueuePresentKHR` (fila do jogo), um compute shader lê a profundidade
//! da cena (amostra 0, se MSAA) por uma view nossa da imagem do jogo e grava
//! numa imagem R32F nossa, uma por proxy. A imagem do jogo volta ao layout
//! em que estava; o conteúdo dela não muda.
//!
//! `ROSE_FSR_DEPTH=0` desliga; o padrão é profundidade invertida (a do ROSE:
//! 1 perto, 0 no céu); `ROSE_FSR_DEPTH=std` para a convencional.

use crate::capture::Found;
use crate::state::DeviceData;
use ash::vk;

pub fn enabled() -> bool {
    std::env::var("ROSE_FSR_DEPTH")
        .map(|v| v.trim() != "0")
        .unwrap_or(true)
}

/// Imagem R32F (storage) com a profundidade copiada, uma por proxy.
pub struct DepthImg {
    pub image: vk::Image,
    mem: vk::DeviceMemory,
    view: vk::ImageView,
}

pub unsafe fn create_images(
    d: &DeviceData,
    extent: vk::Extent2D,
    n: usize,
    families: &[u32],
) -> Result<Vec<DepthImg>, vk::Result> {
    let mut out = Vec::new();
    for _ in 0..n {
        match create_image(d, extent, families) {
            Ok(i) => out.push(i),
            Err(e) => {
                destroy_images(d, &mut out);
                return Err(e);
            }
        }
    }
    Ok(out)
}

unsafe fn create_image(
    d: &DeviceData,
    extent: vk::Extent2D,
    families: &[u32],
) -> Result<DepthImg, vk::Result> {
    let dev = &d.fns;
    let mut ci = vk::ImageCreateInfo::default()
        .image_type(vk::ImageType::TYPE_2D)
        .format(vk::Format::R32_SFLOAT)
        .extent(vk::Extent3D {
            width: extent.width,
            height: extent.height,
            depth: 1,
        })
        .mip_levels(1)
        .array_layers(1)
        .samples(vk::SampleCountFlags::TYPE_1)
        .tiling(vk::ImageTiling::OPTIMAL)
        .usage(vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::TRANSFER_SRC)
        .initial_layout(vk::ImageLayout::UNDEFINED);
    ci = if families.len() > 1 {
        ci.sharing_mode(vk::SharingMode::CONCURRENT)
            .queue_family_indices(families)
    } else {
        ci.sharing_mode(vk::SharingMode::EXCLUSIVE)
    };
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
        Ok(m) => m,
        Err(e) => {
            dev.destroy_image(image, None);
            return Err(e);
        }
    };
    let view = dev.bind_image_memory(image, mem, 0).and_then(|_| {
        dev.create_image_view(
            &vk::ImageViewCreateInfo::default()
                .image(image)
                .view_type(vk::ImageViewType::TYPE_2D)
                .format(vk::Format::R32_SFLOAT)
                .subresource_range(crate::common::color_range(1)),
            None,
        )
    });
    match view {
        Ok(view) => Ok(DepthImg { image, mem, view }),
        Err(e) => {
            dev.destroy_image(image, None);
            dev.free_memory(mem, None);
            Err(e)
        }
    }
}

pub unsafe fn destroy_images(d: &DeviceData, v: &mut Vec<DepthImg>) {
    destroy_all(d, v);
    v.clear();
}

/// Destrói sem esvaziar (para quem só tem `&`); as imagens não podem mais ser usadas.
pub unsafe fn destroy_all(d: &DeviceData, v: &[DepthImg]) {
    for i in v {
        d.fns.destroy_image_view(i.view, None);
        d.fns.destroy_image(i.image, None);
        d.fns.free_memory(i.mem, None);
    }
}

/// Pipeline da cópia, criada na primeira vez (precisa saber se é MSAA).
pub struct Pipe {
    samples: vk::SampleCountFlags,
    sampler: vk::Sampler,
    dsl: vk::DescriptorSetLayout,
    layout: vk::PipelineLayout,
    pipe: vk::Pipeline,
    pool: vk::DescriptorPool,
    sets: Vec<vk::DescriptorSet>,
    /// View do jogo escrita em cada set (para só reescrever quando muda).
    written: Vec<vk::ImageView>,
}

fn spv(bytes: &[u8]) -> Vec<u32> {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| u32::from_le_bytes(*c))
        .collect()
}

impl Pipe {
    pub unsafe fn new(
        d: &DeviceData,
        samples: vk::SampleCountFlags,
        n: usize,
    ) -> Result<Pipe, vk::Result> {
        let dev = &d.fns;
        let mut me = Pipe {
            samples,
            sampler: vk::Sampler::null(),
            dsl: vk::DescriptorSetLayout::null(),
            layout: vk::PipelineLayout::null(),
            pipe: vk::Pipeline::null(),
            pool: vk::DescriptorPool::null(),
            sets: Vec::new(),
            written: vec![vk::ImageView::null(); n],
        };
        let r = (|| -> Result<(), vk::Result> {
            me.sampler = dev.create_sampler(
                &vk::SamplerCreateInfo::default()
                    .mag_filter(vk::Filter::NEAREST)
                    .min_filter(vk::Filter::NEAREST)
                    .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE),
                None,
            )?;
            let b = [
                vk::DescriptorSetLayoutBinding::default()
                    .binding(0)
                    .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::COMPUTE),
                vk::DescriptorSetLayoutBinding::default()
                    .binding(1)
                    .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::COMPUTE),
            ];
            me.dsl = dev.create_descriptor_set_layout(
                &vk::DescriptorSetLayoutCreateInfo::default().bindings(&b),
                None,
            )?;
            let ranges = [vk::PushConstantRange {
                stage_flags: vk::ShaderStageFlags::COMPUTE,
                offset: 0,
                size: 8,
            }];
            let dsls = [me.dsl];
            me.layout = dev.create_pipeline_layout(
                &vk::PipelineLayoutCreateInfo::default()
                    .set_layouts(&dsls)
                    .push_constant_ranges(&ranges),
                None,
            )?;
            let code = if samples == vk::SampleCountFlags::TYPE_1 {
                spv(include_bytes!(concat!(env!("OUT_DIR"), "/depth_1x.spv")))
            } else {
                spv(include_bytes!(concat!(env!("OUT_DIR"), "/depth_ms.spv")))
            };
            let module =
                dev.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&code), None)?;
            let stage = vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::COMPUTE)
                .module(module)
                .name(c"main");
            let info = [vk::ComputePipelineCreateInfo::default()
                .stage(stage)
                .layout(me.layout)];
            let r = dev.create_compute_pipelines(vk::PipelineCache::null(), &info, None);
            dev.destroy_shader_module(module, None);
            me.pipe = r.map_err(|(_, e)| e)?[0];
            let n = me.written.len() as u32;
            let sizes = [
                vk::DescriptorPoolSize {
                    ty: vk::DescriptorType::COMBINED_IMAGE_SAMPLER,
                    descriptor_count: n,
                },
                vk::DescriptorPoolSize {
                    ty: vk::DescriptorType::STORAGE_IMAGE,
                    descriptor_count: n,
                },
            ];
            me.pool = dev.create_descriptor_pool(
                &vk::DescriptorPoolCreateInfo::default()
                    .max_sets(n)
                    .pool_sizes(&sizes),
                None,
            )?;
            let layouts = vec![me.dsl; n as usize];
            me.sets = dev.allocate_descriptor_sets(
                &vk::DescriptorSetAllocateInfo::default()
                    .descriptor_pool(me.pool)
                    .set_layouts(&layouts),
            )?;
            Ok(())
        })();
        match r {
            Ok(()) => Ok(me),
            Err(e) => {
                me.destroy(d);
                Err(e)
            }
        }
    }

    pub fn samples(&self) -> vk::SampleCountFlags {
        self.samples
    }

    pub unsafe fn destroy(&mut self, d: &DeviceData) {
        let dev = &d.fns;
        if self.pool != vk::DescriptorPool::null() {
            dev.destroy_descriptor_pool(self.pool, None);
        }
        if self.pipe != vk::Pipeline::null() {
            dev.destroy_pipeline(self.pipe, None);
        }
        if self.layout != vk::PipelineLayout::null() {
            dev.destroy_pipeline_layout(self.layout, None);
        }
        if self.dsl != vk::DescriptorSetLayout::null() {
            dev.destroy_descriptor_set_layout(self.dsl, None);
        }
        if self.sampler != vk::Sampler::null() {
            dev.destroy_sampler(self.sampler, None);
        }
    }

    /// Grava a cópia da profundidade do jogo (`f`) para `dst` (o set `p`).
    /// `dst` fica em GENERAL. O set de `p` não está em uso: o cmd anterior
    /// de `p` já terminou (precede ready[p]).
    pub unsafe fn record(
        &mut self,
        d: &DeviceData,
        cmd: vk::CommandBuffer,
        f: &Found,
        game_view: vk::ImageView,
        dst: &DepthImg,
        p: usize,
    ) {
        let dev = &d.fns;
        let Some(depth) = f.depth else { return };
        let ro = vk::ImageLayout::DEPTH_STENCIL_READ_ONLY_OPTIMAL;
        if self.written[p] != game_view {
            let src = [vk::DescriptorImageInfo {
                sampler: self.sampler,
                image_view: game_view,
                image_layout: ro,
            }];
            let out = [vk::DescriptorImageInfo {
                sampler: vk::Sampler::null(),
                image_view: dst.view,
                image_layout: vk::ImageLayout::GENERAL,
            }];
            let w = [
                vk::WriteDescriptorSet::default()
                    .dst_set(self.sets[p])
                    .dst_binding(0)
                    .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .image_info(&src),
                vk::WriteDescriptorSet::default()
                    .dst_set(self.sets[p])
                    .dst_binding(1)
                    .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                    .image_info(&out),
            ];
            dev.update_descriptor_sets(&w, &[]);
            self.written[p] = game_view;
        }
        let zr = vk::ImageSubresourceRange {
            aspect_mask: crate::capture::depth_aspects(f.depth_format),
            base_mip_level: 0,
            level_count: 1,
            base_array_layer: 0,
            layer_count: 1,
        };
        let bar = |img, range, a0, a1, l0, l1| {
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
        let zw = vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE | vk::AccessFlags::MEMORY_WRITE;
        let pre = [
            bar(
                depth,
                zr,
                zw,
                vk::AccessFlags::SHADER_READ,
                f.depth_layout,
                ro,
            ),
            bar(
                dst.image,
                crate::common::color_range(1),
                vk::AccessFlags::empty(),
                vk::AccessFlags::SHADER_WRITE,
                vk::ImageLayout::UNDEFINED,
                vk::ImageLayout::GENERAL,
            ),
        ];
        dev.cmd_pipeline_barrier(
            cmd,
            vk::PipelineStageFlags::ALL_COMMANDS,
            vk::PipelineStageFlags::COMPUTE_SHADER,
            vk::DependencyFlags::empty(),
            &[],
            &[],
            &pre,
        );
        dev.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, self.pipe);
        dev.cmd_bind_descriptor_sets(
            cmd,
            vk::PipelineBindPoint::COMPUTE,
            self.layout,
            0,
            &[self.sets[p]],
            &[],
        );
        let size = [f.w as i32, f.h as i32];
        let bytes: Vec<u8> = size.iter().flat_map(|v| v.to_le_bytes()).collect();
        dev.cmd_push_constants(cmd, self.layout, vk::ShaderStageFlags::COMPUTE, 0, &bytes);
        dev.cmd_dispatch(cmd, f.w.div_ceil(8), f.h.div_ceil(8), 1);
        let post = [
            bar(
                depth,
                zr,
                vk::AccessFlags::SHADER_READ,
                vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_READ
                    | vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE
                    | vk::AccessFlags::MEMORY_READ
                    | vk::AccessFlags::MEMORY_WRITE,
                ro,
                f.depth_layout,
            ),
            bar(
                dst.image,
                crate::common::color_range(1),
                vk::AccessFlags::SHADER_WRITE,
                vk::AccessFlags::MEMORY_READ,
                vk::ImageLayout::GENERAL,
                vk::ImageLayout::GENERAL,
            ),
        ];
        dev.cmd_pipeline_barrier(
            cmd,
            vk::PipelineStageFlags::COMPUTE_SHADER,
            vk::PipelineStageFlags::ALL_COMMANDS,
            vk::DependencyFlags::empty(),
            &[],
            &[],
            &post,
        );
    }
}
