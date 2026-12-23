//! Câmera reconstruída pela profundidade.
//!
//! O ROSE não entrega o movimento de cada pixel, mas com a profundidade da
//! cena dá para reconstruir o da câmera: por quadro real, um Gauss-Newton
//! robusto (`camacc`/`camsolve`, tudo na GPU, sem leitura de volta) acha a
//! rotação e a translação que levam os pontos do quadro anterior aos do
//! atual, usando os vetores do fluxo como correspondências. Com isso o
//! cenário estático (chão, paredes, personagens parados) tem movimento
//! geométrico exato, inclusive bordas, partes finas e o que aparece de trás
//! de algo. `camstatic` marca o que se move sozinho (fica com o fluxo).
//!
//! Por quadro gerado, `camsplat` projeta os pixels estáticos de cada quadro
//! real para o instante t (superfície mais perto vence) e `interp.comp`
//! volta de cada pixel ao quadro real com essa profundidade.
//!
//! Previsão (`campred` + `camphoto`), antes da estimativa de movimento: das
//! candidatas parada, câmera do quadro anterior (num giro a velocidade muda
//! pouco) e rotação tirada do movimento global, fica a de menor erro
//! fotométrico (imagem contra imagem pela profundidade, nível 1/16). Ela
//! vira um campo de vetores candidato nos níveis grossos do `me.comp` e o
//! ponto de partida do ajuste pelo fluxo: segura os giros rápidos, em que a
//! busca sozinha se perde.
//!
//! Foco: 45° de campo vertical (medido nos dumps do ROSE); `ROSE_FSR_FOVY`
//! muda, `ROSE_FSR_CAMERA=0` desliga.

use crate::interp::{Img, Pc, compute_barrier, create_img, destroy_img, mem_barrier, spv};
use crate::state::DeviceData;
use ash::vk;

/// Iterações do Gauss-Newton e escala do robusto (pixels), da maior à menor.
const ITERS: usize = 12;
const SIGMA0: f32 = 64.0;
const SIGMA1: f32 = 1.5;
/// Passo da grade de pontos, em texels do fluxo (meia resolução).
const GRID_STEP: u32 = 6;
/// Fração mínima de pontos que concordam (< 3 px) para usar a câmera no quadro.
const MIN_INLIERS: f32 = 0.3;
/// Máscara de estático: mesma superfície (prof. relativa) e cor.
const Z_SAME: f32 = 0.04;
const COLOR_SAME: f32 = 40.0 / 255.0;
/// ...a menos que o fluxo, apontando para outro lugar (mais que isto, em
/// pixels), explique a cor bem melhor que a câmera.
const FLOW_AGREE_PX: f32 = 3.0;
/// `ROSE_FSR_CAM_FLOWAGREE=0` desliga o teste (para comparar).
static FLOW_AGREE: std::sync::LazyLock<f32> = std::sync::LazyLock::new(|| {
    if std::env::var("ROSE_FSR_CAM_FLOWAGREE").is_ok_and(|v| v.trim() == "0") {
        1e9
    } else {
        FLOW_AGREE_PX
    }
});
/// Previsão: confiança mínima da busca global para virar candidata.
const PRED_MIN_CONF: f32 = 0.15;
/// Escolha da candidata: escala do robusto (luminância 0..1).
const PHOTO_SIGMA: f32 = 0.05;
/// Valores por grupo em `camacc` (espelha NV do shader).
const NV: u32 = 30;
const STATE_SIZE: u64 = 80;
/// Anel de leitura do estado pela CPU (só para o log): lido 8 quadros
/// depois, quando a GPU com certeza já terminou (a thread espera a cada 3).
const RING: usize = 8;

pub fn enabled() -> bool {
    std::env::var("ROSE_FSR_CAMERA")
        .map(|v| v.trim() != "0")
        .unwrap_or(true)
}

fn fovy_deg() -> f32 {
    std::env::var("ROSE_FSR_FOVY")
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .filter(|v: &f32| *v > 5.0 && *v < 170.0)
        .unwrap_or(45.0)
}

struct Buf {
    buf: vk::Buffer,
    mem: vk::DeviceMemory,
}

unsafe fn create_buf(
    d: &DeviceData,
    size: u64,
    usage: vk::BufferUsageFlags,
) -> Result<Buf, vk::Result> {
    create_buf_mem(d, size, usage, vk::MemoryPropertyFlags::DEVICE_LOCAL)
}

unsafe fn create_buf_mem(
    d: &DeviceData,
    size: u64,
    usage: vk::BufferUsageFlags,
    props: vk::MemoryPropertyFlags,
) -> Result<Buf, vk::Result> {
    let dev = &d.fns;
    let buf = dev.create_buffer(
        &vk::BufferCreateInfo::default()
            .size(size)
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE),
        None,
    )?;
    let req = dev.get_buffer_memory_requirements(buf);
    let Some(mt) = d.memory_type(req.memory_type_bits, props) else {
        dev.destroy_buffer(buf, None);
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
            dev.destroy_buffer(buf, None);
            return Err(e);
        }
    };
    if let Err(e) = dev.bind_buffer_memory(buf, mem, 0) {
        dev.destroy_buffer(buf, None);
        dev.free_memory(mem, None);
        return Err(e);
    }
    Ok(Buf { buf, mem })
}

/// Views das imagens da interpolação que a câmera lê.
pub struct Views {
    pub flow: vk::ImageView,
    pub flow_size: (u32, u32),
    pub zhist: [vk::ImageView; 2],
    pub hist: [vk::ImageView; 2],
    pub early: [vk::ImageView; 2],
    /// Movimento global (1x1) e campo previsto (escrito por `campred`).
    pub global: vk::ImageView,
    pub pred: vk::ImageView,
    /// Luminância no nível 1/16 [paridade] e o tamanho dele.
    pub pyr: [vk::ImageView; 2],
    pub pyr_size: (u32, u32),
    pub sampler: vk::Sampler,
}

pub struct Cam {
    /// Layout e set do conjunto 1 de `interp.comp`.
    pub dsl_interp: vk::DescriptorSetLayout,
    pub set_interp: vk::DescriptorSet,
    dsl: vk::DescriptorSetLayout,
    layout: vk::PipelineLayout,
    pool: vk::DescriptorPool,
    /// [cur][0: cores do histórico, 1: cenas cedo]
    sets: [[vk::DescriptorSet; 2]; 2],
    pipes: Vec<vk::Pipeline>, // acc, solve, static, splat
    state: Buf,
    part: Buf,
    /// Câmera do quadro anterior (para a previsão) e se já foi inicializada.
    prior: Buf,
    primed: bool,
    /// Cópias do estado para a CPU (anel) e o que já foi contado.
    rb: Buf,
    /// Endereço do mapeamento (usize: a câmera vai para a thread de apresentação).
    rb_ptr: usize,
    rb_written: [bool; RING],
    frames: usize,
    /// (quadros estimados, válidos, soma das concordâncias) desde a última leitura.
    acc: (u32, u32, f32),
    /// Origem da câmera inicial: [parada, anterior, global].
    acc_src: [u32; 3],
    stat: Vec<Img>, // [anterior, atual]
    zb: Vec<Img>,   // [anterior -> t, atual -> t]
    extent: vk::Extent2D,
    flow_size: (u32, u32),
    grid_w: u32,
    n: u32,
    n_wg: u32,
    pyr_size: (u32, u32),
    focal: f32,
}

impl Cam {
    pub unsafe fn new(d: &DeviceData, extent: vk::Extent2D, v: &Views) -> Result<Cam, vk::Result> {
        let dev = &d.fns;
        let grid_w = v.flow_size.0.div_ceil(GRID_STEP);
        let n = grid_w * v.flow_size.1.div_ceil(GRID_STEP);
        let n_wg = n.div_ceil(256);
        let focal = 0.5 * extent.height as f32 / (fovy_deg().to_radians() * 0.5).tan();
        let mut me = Cam {
            dsl_interp: vk::DescriptorSetLayout::null(),
            set_interp: vk::DescriptorSet::null(),
            dsl: vk::DescriptorSetLayout::null(),
            layout: vk::PipelineLayout::null(),
            pool: vk::DescriptorPool::null(),
            sets: [[vk::DescriptorSet::null(); 2]; 2],
            pipes: Vec::new(),
            state: Buf {
                buf: vk::Buffer::null(),
                mem: vk::DeviceMemory::null(),
            },
            part: Buf {
                buf: vk::Buffer::null(),
                mem: vk::DeviceMemory::null(),
            },
            prior: Buf {
                buf: vk::Buffer::null(),
                mem: vk::DeviceMemory::null(),
            },
            primed: false,
            rb: Buf {
                buf: vk::Buffer::null(),
                mem: vk::DeviceMemory::null(),
            },
            rb_ptr: 0,
            rb_written: [false; RING],
            frames: 0,
            acc: (0, 0, 0.0),
            acc_src: [0; 3],
            stat: Vec::new(),
            zb: Vec::new(),
            extent,
            flow_size: v.flow_size,
            grid_w,
            n,
            n_wg,
            pyr_size: v.pyr_size,
            focal,
        };
        let r = (|| -> Result<(), vk::Result> {
            let (w, h) = (extent.width, extent.height);
            let storage = vk::ImageUsageFlags::STORAGE;
            for _ in 0..2 {
                me.stat
                    .push(create_img(d, vk::Format::R16_SFLOAT, w, h, storage)?);
                me.zb.push(create_img(
                    d,
                    vk::Format::R32_UINT,
                    w,
                    h,
                    storage | vk::ImageUsageFlags::TRANSFER_DST,
                )?);
            }
            let sb = vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_DST;
            // Estado (80 bytes) + 3 câmeras candidatas da previsão.
            me.state = create_buf(d, 512, sb | vk::BufferUsageFlags::TRANSFER_SRC)?;
            me.rb = create_buf_mem(
                d,
                RING as u64 * STATE_SIZE,
                vk::BufferUsageFlags::TRANSFER_DST,
                vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
            )?;
            me.rb_ptr =
                dev.map_memory(me.rb.mem, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty())? as usize;
            let photo_wg = (v.pyr_size.0 * v.pyr_size.1).div_ceil(256);
            me.part = create_buf(d, (n_wg.max(photo_wg) * NV * 4) as u64, sb)?;
            me.prior = create_buf(d, 256, sb | vk::BufferUsageFlags::TRANSFER_SRC)?;

            let binding = |b: u32, ty: vk::DescriptorType| {
                vk::DescriptorSetLayoutBinding::default()
                    .binding(b)
                    .descriptor_type(ty)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::COMPUTE)
            };
            let ty = |b: u32| match b {
                0..=4 | 13..=15 => vk::DescriptorType::COMBINED_IMAGE_SAMPLER,
                5 | 6 | 11 => vk::DescriptorType::STORAGE_BUFFER,
                _ => vk::DescriptorType::STORAGE_IMAGE,
            };
            let bs: Vec<_> = (0..16).map(|b| binding(b, ty(b))).collect();
            me.dsl = dev.create_descriptor_set_layout(
                &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bs),
                None,
            )?;
            let bi: Vec<_> = (0..5)
                .map(|b| {
                    binding(
                        b,
                        if b == 0 {
                            vk::DescriptorType::STORAGE_BUFFER
                        } else {
                            vk::DescriptorType::STORAGE_IMAGE
                        },
                    )
                })
                .collect();
            me.dsl_interp = dev.create_descriptor_set_layout(
                &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bi),
                None,
            )?;
            let ranges = [vk::PushConstantRange {
                stage_flags: vk::ShaderStageFlags::COMPUTE,
                offset: 0,
                size: std::mem::size_of::<Pc>() as u32,
            }];
            let dsls = [me.dsl];
            me.layout = dev.create_pipeline_layout(
                &vk::PipelineLayoutCreateInfo::default()
                    .set_layouts(&dsls)
                    .push_constant_ranges(&ranges),
                None,
            )?;
            let sizes = [
                vk::DescriptorPoolSize {
                    ty: vk::DescriptorType::COMBINED_IMAGE_SAMPLER,
                    descriptor_count: 8 * 4,
                },
                vk::DescriptorPoolSize {
                    ty: vk::DescriptorType::STORAGE_BUFFER,
                    descriptor_count: 3 * 4 + 1,
                },
                vk::DescriptorPoolSize {
                    ty: vk::DescriptorType::STORAGE_IMAGE,
                    descriptor_count: 5 * 4 + 4,
                },
            ];
            me.pool = dev.create_descriptor_pool(
                &vk::DescriptorPoolCreateInfo::default()
                    .max_sets(5)
                    .pool_sizes(&sizes),
                None,
            )?;
            let layouts = [me.dsl, me.dsl, me.dsl, me.dsl, me.dsl_interp];
            let sets = dev.allocate_descriptor_sets(
                &vk::DescriptorSetAllocateInfo::default()
                    .descriptor_pool(me.pool)
                    .set_layouts(&layouts),
            )?;
            me.sets = [[sets[0], sets[1]], [sets[2], sets[3]]];
            me.set_interp = sets[4];

            let img_info = |view: vk::ImageView, sampler: vk::Sampler| {
                [vk::DescriptorImageInfo {
                    sampler,
                    image_view: view,
                    image_layout: vk::ImageLayout::GENERAL,
                }]
            };
            let state_info = [vk::DescriptorBufferInfo {
                buffer: me.state.buf,
                offset: 0,
                range: vk::WHOLE_SIZE,
            }];
            let part_info = [vk::DescriptorBufferInfo {
                buffer: me.part.buf,
                offset: 0,
                range: vk::WHOLE_SIZE,
            }];
            let prior_info = [vk::DescriptorBufferInfo {
                buffer: me.prior.buf,
                offset: 0,
                range: vk::WHOLE_SIZE,
            }];
            let pred_info = img_info(v.pred, vk::Sampler::null());
            let global_info = img_info(v.global, v.sampler);
            for cur in 0..2 {
                let prev = 1 - cur;
                for e in 0..2 {
                    let set = me.sets[cur][e];
                    let colors = if e == 1 { v.early } else { v.hist };
                    let samp = [
                        img_info(v.flow, v.sampler),
                        img_info(v.zhist[prev], v.sampler),
                        img_info(v.zhist[cur], v.sampler),
                        img_info(colors[prev], v.sampler),
                        img_info(colors[cur], v.sampler),
                    ];
                    let stor = [
                        img_info(me.stat[0].view, vk::Sampler::null()),
                        img_info(me.stat[1].view, vk::Sampler::null()),
                        img_info(me.zb[0].view, vk::Sampler::null()),
                        img_info(me.zb[1].view, vk::Sampler::null()),
                    ];
                    let mut w: Vec<vk::WriteDescriptorSet<'_>> = Vec::new();
                    for (b, info) in samp.iter().enumerate() {
                        w.push(
                            vk::WriteDescriptorSet::default()
                                .dst_set(set)
                                .dst_binding(b as u32)
                                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                                .image_info(info),
                        );
                    }
                    w.push(
                        vk::WriteDescriptorSet::default()
                            .dst_set(set)
                            .dst_binding(5)
                            .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                            .buffer_info(&state_info),
                    );
                    w.push(
                        vk::WriteDescriptorSet::default()
                            .dst_set(set)
                            .dst_binding(6)
                            .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                            .buffer_info(&part_info),
                    );
                    for (k, info) in stor.iter().enumerate() {
                        w.push(
                            vk::WriteDescriptorSet::default()
                                .dst_set(set)
                                .dst_binding(7 + k as u32)
                                .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                                .image_info(info),
                        );
                    }
                    w.push(
                        vk::WriteDescriptorSet::default()
                            .dst_set(set)
                            .dst_binding(11)
                            .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                            .buffer_info(&prior_info),
                    );
                    w.push(
                        vk::WriteDescriptorSet::default()
                            .dst_set(set)
                            .dst_binding(12)
                            .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                            .image_info(&pred_info),
                    );
                    w.push(
                        vk::WriteDescriptorSet::default()
                            .dst_set(set)
                            .dst_binding(13)
                            .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                            .image_info(&global_info),
                    );
                    let lum = [
                        img_info(v.pyr[prev], v.sampler),
                        img_info(v.pyr[cur], v.sampler),
                    ];
                    for (k, info) in lum.iter().enumerate() {
                        w.push(
                            vk::WriteDescriptorSet::default()
                                .dst_set(set)
                                .dst_binding(14 + k as u32)
                                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                                .image_info(info),
                        );
                    }
                    dev.update_descriptor_sets(&w, &[]);
                }
            }
            {
                let set = me.set_interp;
                let stor = [
                    img_info(me.zb[0].view, vk::Sampler::null()),
                    img_info(me.zb[1].view, vk::Sampler::null()),
                    img_info(me.stat[0].view, vk::Sampler::null()),
                    img_info(me.stat[1].view, vk::Sampler::null()),
                ];
                let mut w = vec![
                    vk::WriteDescriptorSet::default()
                        .dst_set(set)
                        .dst_binding(0)
                        .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                        .buffer_info(&state_info),
                ];
                for (k, info) in stor.iter().enumerate() {
                    w.push(
                        vk::WriteDescriptorSet::default()
                            .dst_set(set)
                            .dst_binding(1 + k as u32)
                            .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                            .image_info(info),
                    );
                }
                dev.update_descriptor_sets(&w, &[]);
            }

            let codes = [
                spv(include_bytes!(concat!(env!("OUT_DIR"), "/camacc.spv"))),
                spv(include_bytes!(concat!(env!("OUT_DIR"), "/camsolve.spv"))),
                spv(include_bytes!(concat!(env!("OUT_DIR"), "/camstatic.spv"))),
                spv(include_bytes!(concat!(env!("OUT_DIR"), "/camsplat.spv"))),
                spv(include_bytes!(concat!(env!("OUT_DIR"), "/campred.spv"))),
                spv(include_bytes!(concat!(env!("OUT_DIR"), "/camphoto.spv"))),
            ];
            for code in &codes {
                let module = dev.create_shader_module(
                    &vk::ShaderModuleCreateInfo::default().code(code),
                    None,
                )?;
                let stage = vk::PipelineShaderStageCreateInfo::default()
                    .stage(vk::ShaderStageFlags::COMPUTE)
                    .module(module)
                    .name(c"main");
                let info = [vk::ComputePipelineCreateInfo::default()
                    .stage(stage)
                    .layout(me.layout)];
                let r = dev.create_compute_pipelines(vk::PipelineCache::null(), &info, None);
                dev.destroy_shader_module(module, None);
                match r {
                    Ok(p) => me.pipes.push(p[0]),
                    Err((_, e)) => return Err(e),
                }
            }
            Ok(())
        })();
        if let Err(e) = r {
            me.destroy(d);
            return Err(e);
        }
        Ok(me)
    }

    pub unsafe fn destroy(&mut self, d: &DeviceData) {
        let dev = &d.fns;
        for p in self.pipes.drain(..) {
            dev.destroy_pipeline(p, None);
        }
        if self.pool != vk::DescriptorPool::null() {
            dev.destroy_descriptor_pool(self.pool, None);
            self.pool = vk::DescriptorPool::null();
        }
        if self.layout != vk::PipelineLayout::null() {
            dev.destroy_pipeline_layout(self.layout, None);
            self.layout = vk::PipelineLayout::null();
        }
        for dsl in [&mut self.dsl, &mut self.dsl_interp] {
            if *dsl != vk::DescriptorSetLayout::null() {
                dev.destroy_descriptor_set_layout(*dsl, None);
                *dsl = vk::DescriptorSetLayout::null();
            }
        }
        if self.rb_ptr != 0 {
            dev.unmap_memory(self.rb.mem);
            self.rb_ptr = 0;
        }
        for b in [
            &mut self.state,
            &mut self.part,
            &mut self.prior,
            &mut self.rb,
        ] {
            if b.buf != vk::Buffer::null() {
                dev.destroy_buffer(b.buf, None);
                dev.free_memory(b.mem, None);
                b.buf = vk::Buffer::null();
            }
        }
        for i in self.stat.drain(..).chain(self.zb.drain(..)) {
            destroy_img(d, &i);
        }
    }

    /// Imagens que precisam ir de UNDEFINED para GENERAL na primeira vez.
    pub fn images(&self) -> Vec<vk::Image> {
        self.stat
            .iter()
            .chain(self.zb.iter())
            .map(|i| i.image)
            .collect()
    }

    unsafe fn dispatch(
        &self,
        dev: &ash::Device,
        cmd: vk::CommandBuffer,
        pipe: usize,
        set: vk::DescriptorSet,
        pc: &Pc,
        g: (u32, u32),
    ) {
        dev.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, self.pipes[pipe]);
        dev.cmd_bind_descriptor_sets(
            cmd,
            vk::PipelineBindPoint::COMPUTE,
            self.layout,
            0,
            &[set],
            &[],
        );
        dev.cmd_push_constants(
            cmd,
            self.layout,
            vk::ShaderStageFlags::COMPUTE,
            0,
            pc.bytes(),
        );
        dev.cmd_dispatch(cmd, g.0, g.1, 1);
        #[cfg(test)]
        crate::common::prof::mark(
            dev,
            cmd,
            [
                "camacc",
                "camsolve",
                "camstatic",
                "camsplat",
                "campred",
                "camphoto",
            ][pipe],
        );
    }

    /// Bytes de um estado: R = I, T = 0, inválido, com o foco.
    fn identity_state(&self) -> Vec<u8> {
        let init: [f32; 20] = [
            1.0, 0.0, 0.0, 0.0, //
            0.0, 1.0, 0.0, 0.0, //
            0.0, 0.0, 1.0, 0.0, //
            0.0, 0.0, 0.0, 0.0, //
            0.0, self.focal, 0.0, 0.0,
        ];
        let bytes: Vec<u8> = init.iter().flat_map(|v| v.to_le_bytes()).collect();
        debug_assert_eq!(bytes.len() as u64, STATE_SIZE);
        bytes
    }

    unsafe fn to_transfer(dev: &ash::Device, cmd: vk::CommandBuffer) {
        mem_barrier(
            dev,
            cmd,
            vk::PipelineStageFlags::ALL_COMMANDS,
            vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE,
            vk::PipelineStageFlags::TRANSFER,
            vk::AccessFlags::TRANSFER_WRITE,
        );
    }

    /// Câmera inicial deste quadro e campo de vetores previsto, antes da
    /// estimativa de movimento. Precisa da profundidade atual e do movimento
    /// global prontos.
    pub unsafe fn record_predict(
        &mut self,
        dev: &ash::Device,
        cmd: vk::CommandBuffer,
        cur: usize,
        flow_scale: f32,
        rev: bool,
    ) {
        if !self.primed {
            Self::to_transfer(dev, cmd);
            dev.cmd_update_buffer(cmd, self.prior.buf, 0, &self.identity_state());
            compute_barrier(dev, cmd);
            self.primed = true;
        }
        if cfg!(test) && std::env::var("ROSE_FSR_CAM_PRED_OFF").is_ok_and(|v| v == "1") {
            Self::to_transfer(dev, cmd);
            dev.cmd_update_buffer(cmd, self.state.buf, 0, &self.identity_state());
            compute_barrier(dev, cmd);
            return;
        }
        let set = self.sets[cur][0];
        let pred_pc = |mode: i32, groups: i32| Pc {
            out_size: [self.flow_size.0 as i32, self.flow_size.1 as i32],
            f: [self.focal, flow_scale, PRED_MIN_CONF, 0.0],
            i: [mode, groups, 0, 0],
            j: [0, rev as i32, 0, 0],
            ..Default::default()
        };
        let (lw, lh) = self.pyr_size;
        let groups = (lw * lh).div_ceil(256);
        // 1. candidatas (parada, anterior, global) e a de menor custo no nível 1/16
        self.dispatch(dev, cmd, 4, set, &pred_pc(0, 0), (1, 1));
        compute_barrier(dev, cmd);
        self.dispatch(
            dev,
            cmd,
            5,
            set,
            &Pc {
                in_size: [lw as i32, lh as i32],
                f: [PHOTO_SIGMA, 0.0, 0.0, 0.0],
                j: [0, rev as i32, 0, 0],
                ..Default::default()
            },
            (groups, 1),
        );
        compute_barrier(dev, cmd);
        self.dispatch(dev, cmd, 4, set, &pred_pc(1, groups as i32), (1, 1));
        compute_barrier(dev, cmd);
        // 2. campo previsto (candidato do me.comp)
        let (fw, fh) = self.flow_size;
        self.dispatch(
            dev,
            cmd,
            4,
            set,
            &pred_pc(2, 0),
            (fw.div_ceil(8), fh.div_ceil(8)),
        );
        compute_barrier(dev, cmd);
    }

    /// Quadro sem estimativa: a próxima previsão não usa a câmera antiga.
    pub unsafe fn invalidate(&self, dev: &ash::Device, cmd: vk::CommandBuffer) {
        if !self.primed {
            return;
        }
        Self::to_transfer(dev, cmd);
        // st.z (iterações do ajuste) fica no byte 72: 0 = sem câmera anterior.
        dev.cmd_fill_buffer(cmd, self.prior.buf, 72, 4, 0);
        compute_barrier(dev, cmd);
    }

    /// Estima a câmera do par (anterior, atual = `cur`) e as máscaras de
    /// estático. Precisa do fluxo fino e das duas profundidades prontos.
    pub unsafe fn record_fit(
        &mut self,
        dev: &ash::Device,
        cmd: vk::CommandBuffer,
        cur: usize,
        early: bool,
        flow_scale: f32,
        rev: bool,
    ) {
        // Estado inicial (câmera prevista) gravado por record_predict.
        let set = self.sets[cur][early as usize];
        let (fw, fh) = self.flow_size;
        // Diagnóstico (testes): ROSE_FSR_CAM_PHOTO_ONLY=1 lê a câmera da previsão.
        let iters =
            if cfg!(test) && std::env::var("ROSE_FSR_CAM_PHOTO_ONLY").is_ok_and(|v| v == "1") {
                0
            } else {
                ITERS
            };
        for k in 0..iters {
            let s = SIGMA0 * (SIGMA1 / SIGMA0).powf(k as f32 / (ITERS - 1) as f32);
            self.dispatch(
                dev,
                cmd,
                0,
                set,
                &Pc {
                    in_size: [fw as i32, fh as i32],
                    f: [s, flow_scale, 0.0, 0.0],
                    i: [GRID_STEP as i32, self.grid_w as i32, self.n as i32, 0],
                    j: [0, rev as i32, 0, 0],
                    ..Default::default()
                },
                (self.n_wg, 1),
            );
            compute_barrier(dev, cmd);
            self.dispatch(
                dev,
                cmd,
                1,
                set,
                &Pc {
                    f: [MIN_INLIERS, 0.0, 0.0, 0.0],
                    i: [self.n_wg as i32, (k + 1 == ITERS) as i32, 0, 0],
                    ..Default::default()
                },
                (1, 1),
            );
            compute_barrier(dev, cmd);
        }
        let (w, h) = (self.extent.width, self.extent.height);
        for which in 0..2 {
            self.dispatch(
                dev,
                cmd,
                2,
                set,
                &Pc {
                    out_size: [w as i32, h as i32],
                    f: [Z_SAME, COLOR_SAME, flow_scale, *FLOW_AGREE],
                    i: [which, 0, 0, 0],
                    j: [0, rev as i32, 0, 0],
                    ..Default::default()
                },
                (w.div_ceil(8), h.div_ceil(8)),
            );
        }
        compute_barrier(dev, cmd);
        // Log: conta a entrada de 8 quadros atrás e copia a deste quadro.
        let slot = self.frames % RING;
        self.frames += 1;
        if self.rb_written[slot] && self.rb_ptr != 0 {
            let base = (self.rb_ptr as *const f32).add(slot * (STATE_SIZE as usize / 4));
            let e = std::slice::from_raw_parts(base, 20);
            self.acc.0 += 1;
            if e[15] > 0.5 {
                self.acc.1 += 1;
            }
            self.acc.2 += e[16];
            self.acc_src[(e[19].max(0.0).round() as usize).min(2)] += 1;
        }
        dev.cmd_copy_buffer(
            cmd,
            self.state.buf,
            self.rb.buf,
            &[vk::BufferCopy {
                src_offset: 0,
                dst_offset: slot as u64 * STATE_SIZE,
                size: STATE_SIZE,
            }],
        );
        self.rb_written[slot] = true;
        // Câmera deste quadro: previsão do próximo.
        dev.cmd_copy_buffer(
            cmd,
            self.state.buf,
            self.prior.buf,
            &[vk::BufferCopy {
                src_offset: 0,
                dst_offset: 0,
                size: STATE_SIZE,
            }],
        );
        compute_barrier(dev, cmd);
    }

    /// (quadros estimados, válidos, concordância média, origem da câmera
    /// inicial [parada, anterior, global]) desde a última chamada.
    pub fn take_stats(&mut self) -> Option<(u32, u32, f32, [u32; 3])> {
        let (n, v, s) = std::mem::take(&mut self.acc);
        let src = std::mem::take(&mut self.acc_src);
        (n > 0).then(|| (n, v, s / n as f32, src))
    }

    /// Estado da última estimativa (depois de a GPU terminar): R (colunas),
    /// T, válido, concordância, origem da previsão.
    #[cfg(test)]
    pub fn last_state(&self) -> Option<[f32; 20]> {
        if self.frames == 0 || self.rb_ptr == 0 {
            return None;
        }
        let slot = (self.frames - 1) % RING;
        let mut e = [0.0f32; 20];
        unsafe {
            let base = (self.rb_ptr as *const f32).add(slot * (STATE_SIZE as usize / 4));
            e.copy_from_slice(std::slice::from_raw_parts(base, 20));
        }
        Some(e)
    }

    /// Máscaras de estático [anterior, atual] (R16F), para diagnóstico.
    #[cfg(test)]
    pub fn stat_images(&self) -> [vk::Image; 2] {
        [self.stat[0].image, self.stat[1].image]
    }

    /// Projeta os dois quadros reais para o instante t (antes de `interp.comp`).
    pub unsafe fn record_splat(
        &self,
        dev: &ash::Device,
        cmd: vk::CommandBuffer,
        cur: usize,
        t: f32,
        rev: bool,
    ) {
        let set = self.sets[cur][0];
        mem_barrier(
            dev,
            cmd,
            vk::PipelineStageFlags::ALL_COMMANDS,
            vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE,
            vk::PipelineStageFlags::TRANSFER,
            vk::AccessFlags::TRANSFER_WRITE,
        );
        let zero = vk::ClearColorValue { uint32: [0; 4] };
        for z in &self.zb {
            dev.cmd_clear_color_image(
                cmd,
                z.image,
                vk::ImageLayout::GENERAL,
                &zero,
                &[crate::common::color_range(1)],
            );
        }
        compute_barrier(dev, cmd);
        let (w, h) = (self.extent.width, self.extent.height);
        for which in 0..2 {
            self.dispatch(
                dev,
                cmd,
                3,
                set,
                &Pc {
                    out_size: [w as i32, h as i32],
                    f: [t, 0.0, 0.0, 0.0],
                    i: [which, 0, 0, 0],
                    j: [0, rev as i32, 0, 0],
                    ..Default::default()
                },
                (w.div_ceil(8), h.div_ceil(8)),
            );
        }
        compute_barrier(dev, cmd);
    }
}
