//! Interpolação de quadros só com a imagem (fase 4, "modo A").
//!
//! Por quadro do jogo (cmd de compute):
//!   1. copia o proxy para `hist[cur]` (formato de trabalho UNORM, bytes crus)
//!   2. luminância em meia resolução + pirâmide (4 níveis: 1/2 .. 1/16)
//!   3. estimativa de movimento simétrica, do nível mais grosso ao mais fino
//!
//! Por quadro gerado (no cmd de present): dispatch de `interp.comp` no
//! instante t, e cópia do resultado para a imagem real do swapchain.
//!
//! Todas as imagens internas ficam em VK_IMAGE_LAYOUT_GENERAL; entre passes
//! usamos barreiras de memória globais (tudo roda na fila própria).

use crate::state::DeviceData;
use ash::vk;

const LEVELS: usize = 5;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct Pc {
    pub(crate) out_size: [i32; 2],
    pub(crate) in_size: [i32; 2],
    pub(crate) f: [f32; 4],
    pub(crate) i: [i32; 4],
    pub(crate) j: [i32; 4],
}

impl Pc {
    pub(crate) fn bytes(&self) -> &[u8] {
        // SAFETY: struct repr(C) só com i32/f32, sem padding.
        unsafe {
            std::slice::from_raw_parts(self as *const Pc as *const u8, std::mem::size_of::<Pc>())
        }
    }
}

pub(crate) struct Img {
    pub(crate) image: vk::Image,
    pub(crate) mem: vk::DeviceMemory,
    pub(crate) view: vk::ImageView,
    pub(crate) w: u32,
    pub(crate) h: u32,
}

/// Parâmetros por nível da estimativa de movimento (nível 0 = 1/2 resolução).
struct MeParams {
    radius: i32,
    step: f32,
    /// Raio do patch, em amostras.
    patch: i32,
    /// Distância entre amostras do patch (2 = patch esparso cobrindo o dobro da área).
    spacing: f32,
}

/// O fluxo final fica no nível 0 (meia resolução, precisão de 1/4 de pixel lá).
const FINE: usize = 0;
const ME: [MeParams; LEVELS] = [
    MeParams {
        radius: 1,
        step: 0.25,
        patch: 1,
        spacing: 1.0,
    },
    MeParams {
        radius: 2,
        step: 0.5,
        patch: 1,
        spacing: 2.0,
    },
    MeParams {
        radius: 1,
        step: 1.0,
        patch: 1,
        spacing: 2.0,
    },
    MeParams {
        radius: 5,
        step: 1.0,
        patch: 2,
        spacing: 1.0,
    },
    // 1/32: alcance ±4 px = ±128 px de vetor simétrico (objetos perto da
    // câmera andam muito, e no sentido oposto ao fundo, quando ela gira).
    MeParams {
        radius: 4,
        step: 1.0,
        patch: 2,
        spacing: 1.0,
    },
];
const LAMBDA_SMOOTH: f32 = 0.15;
/// Alcance da busca de movimento global no nível mais grosso (pixels dele):
/// 12 px em 1/16 = 192 px de vetor simétrico = 384 px por quadro. Medido no
/// nível 1/16, não no mais grosso: em 1/32 um giro moderado vira menos de 1 px.
const GLOBAL_LEVEL: usize = 3;
const GLOBAL_RX: i32 = 12;
const GLOBAL_RY: i32 = 6;
const GLOBAL_N: u32 = ((2 * GLOBAL_RX + 1) * (2 * GLOBAL_RY + 1)) as u32;
const LAMBDA_ZERO: f32 = 0.03;
/// Diferença máxima (0..1) para considerar o pixel parado (UI, HUD).
const STATIC_THRESH: f32 = 1.5 / 255.0;
/// Discordância a partir da qual a amostra interpolada é trocada pelo quadro real.
const ERR_THRESH: f32 = 0.05;
/// Blocos da passada de vetores de frente/fundo, em texels do fluxo fino.
const TILE: u32 = 8;
/// A câmera prevista é candidata só deste nível para cima (1/8): nos finos
/// os vetores já vêm dela pela predição, e lá uma câmera um pouco errada
/// venceria em texturas ambíguas (grama) com margem mínima.
const CAM_PRED_LEVEL: usize = 2;
/// Camada de brilho separada (glow, partículas = cena completa − cena cedo):
/// move com o objeto mais perto da vizinhança, não com o fundo em que está
/// pintada (halo do cabelo descolava nos giros). `ROSE_FSR_GLOW_SPLIT=0`
/// desliga (para comparar).
static GLOW_SPLIT: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
    std::env::var("ROSE_FSR_GLOW_SPLIT")
        .map(|v| v.trim() != "0")
        .unwrap_or(true)
});
/// Candidato da câmera prevista na estimativa de movimento
/// (`ROSE_FSR_CAMPRED=0` desliga, para comparar).
static CAM_PRED_ME: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
    std::env::var("ROSE_FSR_CAMPRED")
        .map(|v| v.trim() != "0")
        .unwrap_or(true)
});

/// Formato de trabalho com o mesmo tamanho de texel do swapchain (cópia crua).
/// Retorna (formato, R/B trocados, variante do shader de saída).
fn work_format(f: vk::Format) -> Option<(vk::Format, bool, usize)> {
    use vk::Format as F;
    Some(match f {
        F::B8G8R8A8_UNORM | F::B8G8R8A8_SRGB => (F::R8G8B8A8_UNORM, true, 0),
        F::R8G8B8A8_UNORM | F::R8G8B8A8_SRGB => (F::R8G8B8A8_UNORM, false, 0),
        F::A2R10G10B10_UNORM_PACK32 => (F::A2B10G10R10_UNORM_PACK32, true, 1),
        F::A2B10G10R10_UNORM_PACK32 => (F::A2B10G10R10_UNORM_PACK32, false, 1),
        F::R16G16B16A16_SFLOAT => (F::R16G16B16A16_SFLOAT, false, 2),
        _ => return None,
    })
}

pub(crate) fn spv(bytes: &[u8]) -> Vec<u32> {
    ash::util::read_spv(&mut std::io::Cursor::new(bytes)).expect("SPIR-V embutido inválido")
}

pub struct Interp {
    swap_rb: bool,
    variant: usize,
    extent: vk::Extent2D,
    hist: Vec<Img>,     // [2]
    pyr: Vec<Vec<Img>>, // [2][LEVELS]
    flow: Vec<Img>,     // [LEVELS]
    out: Img,
    /// Quadro final atual (com interface) quando o histórico guarda só a cena.
    ui: Img,
    ui_valid: bool,
    /// Modo cedo: cena sem nomes/partículas/glow, por paridade (a pirâmide
    /// sai dela) e máscara de texto do mundo, por paridade.
    early: Vec<Img>, // [2]
    tmask: Vec<Img>, // [2]
    /// Custos dos deslocamentos globais e o vetor escolhido (1x1).
    gcost: Img,
    global: Img,
    /// Campo de vetores previsto pela câmera (candidato do me.comp).
    cpred: Img,
    /// Profundidade da cena (R32F) por paridade e vetores de frente/fundo por bloco.
    zhist: Vec<Img>, // [2]
    tiles: Img,
    z_valid: [bool; 2],
    depth_on: bool,
    depth_rev: bool,
    early_valid: [bool; 2],
    text_valid: [bool; 2],
    /// Câmera reconstruída (sempre criada: `interp.comp` usa o conjunto 1).
    cam: Option<crate::cam::Cam>,
    cam_on: bool,
    /// A câmera foi estimada para o par atual.
    cam_ready: bool,
    sampler: vk::Sampler,
    dsl: vk::DescriptorSetLayout,
    layout: vk::PipelineLayout,
    pool: vk::DescriptorPool,
    set_luma: [vk::DescriptorSet; 2],
    set_luma_e: [vk::DescriptorSet; 2],
    set_text: [vk::DescriptorSet; 2],
    set_gsad: [vk::DescriptorSet; 2],
    set_gpick: vk::DescriptorSet,
    set_tiles: [vk::DescriptorSet; 2],
    set_down: [[vk::DescriptorSet; LEVELS]; 2],
    set_me: [[vk::DescriptorSet; LEVELS]; 2],
    set_interp: [vk::DescriptorSet; 2],
    /// Como `set_interp`, mas com as cenas cedo nas cores principais (0, 1);
    /// as completas ficam em 11, 12 para a camada de brilho.
    set_interp_e: [vk::DescriptorSet; 2],
    pipes: Vec<vk::Pipeline>, // luma, down, me, interp, text, gsad, gpick, tiles
    par: usize,
    have_prev: bool,
    initialized: bool,
    debug: i32,
}

unsafe fn format_ok(d: &DeviceData, f: vk::Format, need: vk::FormatFeatureFlags) -> bool {
    let p = d
        .instance
        .fns
        .get_physical_device_format_properties(d.physical, f);
    p.optimal_tiling_features.contains(need)
}

pub(crate) unsafe fn create_img(
    d: &DeviceData,
    format: vk::Format,
    w: u32,
    h: u32,
    usage: vk::ImageUsageFlags,
) -> Result<Img, vk::Result> {
    let dev = &d.fns;
    let image = dev.create_image(
        &vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(format)
            .extent(vk::Extent3D {
                width: w,
                height: h,
                depth: 1,
            })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED),
        None,
    )?;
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
    let res = (|| {
        dev.bind_image_memory(image, mem, 0)?;
        dev.create_image_view(
            &vk::ImageViewCreateInfo::default()
                .image(image)
                .view_type(vk::ImageViewType::TYPE_2D)
                .format(format)
                .subresource_range(crate::common::color_range(1)),
            None,
        )
    })();
    match res {
        Ok(view) => Ok(Img {
            image,
            mem,
            view,
            w,
            h,
        }),
        Err(e) => {
            dev.destroy_image(image, None);
            dev.free_memory(mem, None);
            Err(e)
        }
    }
}

pub(crate) unsafe fn destroy_img(d: &DeviceData, i: &Img) {
    d.fns.destroy_image_view(i.view, None);
    d.fns.destroy_image(i.image, None);
    d.fns.free_memory(i.mem, None);
}

pub unsafe fn mem_barrier(
    dev: &ash::Device,
    cmd: vk::CommandBuffer,
    src_stage: vk::PipelineStageFlags,
    src: vk::AccessFlags,
    dst_stage: vk::PipelineStageFlags,
    dst: vk::AccessFlags,
) {
    let b = [vk::MemoryBarrier::default()
        .src_access_mask(src)
        .dst_access_mask(dst)];
    dev.cmd_pipeline_barrier(
        cmd,
        src_stage,
        dst_stage,
        vk::DependencyFlags::empty(),
        &b,
        &[],
        &[],
    );
}

pub(crate) unsafe fn compute_barrier(dev: &ash::Device, cmd: vk::CommandBuffer) {
    mem_barrier(
        dev,
        cmd,
        vk::PipelineStageFlags::COMPUTE_SHADER | vk::PipelineStageFlags::TRANSFER,
        vk::AccessFlags::SHADER_WRITE | vk::AccessFlags::TRANSFER_WRITE,
        vk::PipelineStageFlags::COMPUTE_SHADER | vk::PipelineStageFlags::TRANSFER,
        vk::AccessFlags::SHADER_READ
            | vk::AccessFlags::TRANSFER_READ
            | vk::AccessFlags::SHADER_WRITE,
    );
}

fn groups(w: u32, h: u32) -> (u32, u32) {
    (w.div_ceil(8), h.div_ceil(8))
}

impl Interp {
    /// `None` se o formato não é suportado; aí a camada só duplica quadros.
    pub unsafe fn new(
        d: &DeviceData,
        format: vk::Format,
        extent: vk::Extent2D,
        debug: u32,
    ) -> Result<Option<Interp>, vk::Result> {
        let Some((work, swap_rb, variant)) = work_format(format) else {
            log!("interpolação: formato {format:?} não suportado; duplicando quadros");
            return Ok(None);
        };
        let ff = vk::FormatFeatureFlags::SAMPLED_IMAGE
            | vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR
            | vk::FormatFeatureFlags::STORAGE_IMAGE;
        for f in [work, vk::Format::R16_SFLOAT, vk::Format::R16G16_SFLOAT] {
            if !format_ok(d, f, ff) {
                log!(
                    "interpolação: {f:?} sem suporte a sampled+linear+storage; duplicando quadros"
                );
                return Ok(None);
            }
        }

        let dev = &d.fns;
        let mut me = Interp {
            swap_rb,
            variant,
            extent,
            hist: Vec::new(),
            pyr: vec![Vec::new(), Vec::new()],
            flow: Vec::new(),
            out: Img {
                image: vk::Image::null(),
                mem: vk::DeviceMemory::null(),
                view: vk::ImageView::null(),
                w: 0,
                h: 0,
            },
            ui: Img {
                image: vk::Image::null(),
                mem: vk::DeviceMemory::null(),
                view: vk::ImageView::null(),
                w: 0,
                h: 0,
            },
            ui_valid: false,
            early: Vec::new(),
            tmask: Vec::new(),
            gcost: Img {
                image: vk::Image::null(),
                mem: vk::DeviceMemory::null(),
                view: vk::ImageView::null(),
                w: 0,
                h: 0,
            },
            global: Img {
                image: vk::Image::null(),
                mem: vk::DeviceMemory::null(),
                view: vk::ImageView::null(),
                w: 0,
                h: 0,
            },
            cpred: Img {
                image: vk::Image::null(),
                mem: vk::DeviceMemory::null(),
                view: vk::ImageView::null(),
                w: 0,
                h: 0,
            },
            zhist: Vec::new(),
            tiles: Img {
                image: vk::Image::null(),
                mem: vk::DeviceMemory::null(),
                view: vk::ImageView::null(),
                w: 0,
                h: 0,
            },
            z_valid: [false; 2],
            depth_on: std::env::var("ROSE_FSR_DEPTH")
                .map(|v| v.trim() != "0")
                .unwrap_or(true),
            // O ROSE usa profundidade invertida (1 perto, 0 = céu); `std` para a convencional.
            depth_rev: std::env::var("ROSE_FSR_DEPTH")
                .map(|v| v.trim() != "std")
                .unwrap_or(true),
            early_valid: [false; 2],
            text_valid: [false; 2],
            cam: None,
            cam_on: crate::cam::enabled(),
            cam_ready: false,
            sampler: vk::Sampler::null(),
            dsl: vk::DescriptorSetLayout::null(),
            layout: vk::PipelineLayout::null(),
            pool: vk::DescriptorPool::null(),
            set_luma: [vk::DescriptorSet::null(); 2],
            set_luma_e: [vk::DescriptorSet::null(); 2],
            set_text: [vk::DescriptorSet::null(); 2],
            set_gsad: [vk::DescriptorSet::null(); 2],
            set_gpick: vk::DescriptorSet::null(),
            set_tiles: [vk::DescriptorSet::null(); 2],
            set_down: [[vk::DescriptorSet::null(); LEVELS]; 2],
            set_me: [[vk::DescriptorSet::null(); LEVELS]; 2],
            set_interp: [vk::DescriptorSet::null(); 2],
            set_interp_e: [vk::DescriptorSet::null(); 2],
            pipes: Vec::new(),
            par: 0,
            have_prev: false,
            initialized: false,
            debug: debug as i32,
        };

        let res = (|| -> Result<(), vk::Result> {
            let (w, h) = (extent.width, extent.height);
            let sampled = vk::ImageUsageFlags::SAMPLED;
            let storage = vk::ImageUsageFlags::STORAGE;
            for _ in 0..2 {
                me.hist.push(create_img(
                    d,
                    work,
                    w,
                    h,
                    sampled | vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::TRANSFER_SRC,
                )?);
            }
            for _ in 0..2 {
                me.early.push(create_img(
                    d,
                    work,
                    w,
                    h,
                    sampled | vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::TRANSFER_SRC,
                )?);
                me.tmask.push(create_img(
                    d,
                    vk::Format::R16_SFLOAT,
                    w,
                    h,
                    sampled | storage,
                )?);
            }
            for par in 0..2 {
                let (mut lw, mut lh) = (w, h);
                for _ in 0..LEVELS {
                    lw = lw.div_ceil(2).max(1);
                    lh = lh.div_ceil(2).max(1);
                    me.pyr[par].push(create_img(
                        d,
                        vk::Format::R16_SFLOAT,
                        lw,
                        lh,
                        sampled | storage,
                    )?);
                }
            }
            for l in 0..LEVELS {
                let (lw, lh) = (me.pyr[0][l].w, me.pyr[0][l].h);
                me.flow.push(create_img(
                    d,
                    vk::Format::R16G16_SFLOAT,
                    lw,
                    lh,
                    sampled | storage,
                )?);
            }
            me.out = create_img(d, work, w, h, storage | vk::ImageUsageFlags::TRANSFER_SRC)?;
            me.gcost = create_img(d, vk::Format::R32_SFLOAT, GLOBAL_N, 1, sampled | storage)?;
            for _ in 0..2 {
                me.zhist.push(create_img(
                    d,
                    vk::Format::R32_SFLOAT,
                    w,
                    h,
                    sampled | vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::TRANSFER_SRC,
                )?);
            }
            {
                let (fw, fh) = (me.flow[FINE].w, me.flow[FINE].h);
                me.tiles = create_img(
                    d,
                    vk::Format::R32G32B32A32_SFLOAT,
                    2 * fw.div_ceil(TILE),
                    fh.div_ceil(TILE),
                    sampled | storage,
                )?;
            }
            me.global = create_img(d, vk::Format::R16G16B16A16_SFLOAT, 1, 1, sampled | storage)?;
            me.cpred = create_img(
                d,
                vk::Format::R16G16_SFLOAT,
                me.flow[FINE].w,
                me.flow[FINE].h,
                sampled | storage,
            )?;
            me.ui = create_img(
                d,
                work,
                w,
                h,
                sampled | vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::TRANSFER_SRC,
            )?;

            me.sampler = dev.create_sampler(
                &vk::SamplerCreateInfo::default()
                    .mag_filter(vk::Filter::LINEAR)
                    .min_filter(vk::Filter::LINEAR)
                    .mipmap_mode(vk::SamplerMipmapMode::NEAREST)
                    .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .max_lod(0.0),
                None,
            )?;

            me.cam = Some(crate::cam::Cam::new(
                d,
                extent,
                &crate::cam::Views {
                    flow: me.flow[FINE].view,
                    flow_size: (me.flow[FINE].w, me.flow[FINE].h),
                    zhist: [me.zhist[0].view, me.zhist[1].view],
                    hist: [me.hist[0].view, me.hist[1].view],
                    early: [me.early[0].view, me.early[1].view],
                    global: me.global.view,
                    pred: me.cpred.view,
                    pyr: [me.pyr[0][GLOBAL_LEVEL].view, me.pyr[1][GLOBAL_LEVEL].view],
                    pyr_size: (me.pyr[0][GLOBAL_LEVEL].w, me.pyr[0][GLOBAL_LEVEL].h),
                    sampler: me.sampler,
                },
            )?);

            // Layout único: 3 samplers (0..2) + 1 storage image (3) + sampler da interface (4).
            // 11, 12: cenas completas (camada de brilho, só interp.comp).
            let bindings: Vec<vk::DescriptorSetLayoutBinding<'_>> = (0..13)
                .map(|b| {
                    vk::DescriptorSetLayoutBinding::default()
                        .binding(b)
                        .descriptor_type(if b == 3 {
                            vk::DescriptorType::STORAGE_IMAGE
                        } else {
                            vk::DescriptorType::COMBINED_IMAGE_SAMPLER
                        })
                        .descriptor_count(1)
                        .stage_flags(vk::ShaderStageFlags::COMPUTE)
                })
                .collect();
            me.dsl = dev.create_descriptor_set_layout(
                &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings),
                None,
            )?;
            let ranges = [vk::PushConstantRange {
                stage_flags: vk::ShaderStageFlags::COMPUTE,
                offset: 0,
                size: std::mem::size_of::<Pc>() as u32,
            }];
            // Conjunto 1: câmera (só interp.comp usa).
            let dsls = [me.dsl, me.cam.as_ref().expect("criada acima").dsl_interp];
            me.layout = dev.create_pipeline_layout(
                &vk::PipelineLayoutCreateInfo::default()
                    .set_layouts(&dsls)
                    .push_constant_ranges(&ranges),
                None,
            )?;

            let n_sets = (2 + 2 * LEVELS + 2 * LEVELS + 2 + 4 + 3 + 2 + 2) as u32;
            let sizes = [
                vk::DescriptorPoolSize {
                    ty: vk::DescriptorType::COMBINED_IMAGE_SAMPLER,
                    descriptor_count: 12 * n_sets,
                },
                vk::DescriptorPoolSize {
                    ty: vk::DescriptorType::STORAGE_IMAGE,
                    descriptor_count: n_sets,
                },
            ];
            me.pool = dev.create_descriptor_pool(
                &vk::DescriptorPoolCreateInfo::default()
                    .max_sets(n_sets)
                    .pool_sizes(&sizes),
                None,
            )?;
            let layouts = vec![me.dsl; n_sets as usize];
            let sets = dev.allocate_descriptor_sets(
                &vk::DescriptorSetAllocateInfo::default()
                    .descriptor_pool(me.pool)
                    .set_layouts(&layouts),
            )?;
            let mut it = sets.into_iter();
            let mut next = || it.next().expect("descriptor sets suficientes");
            for par in 0..2 {
                me.set_luma[par] = next();
                me.set_luma_e[par] = next();
                me.set_text[par] = next();
                me.set_gsad[par] = next();
                me.set_tiles[par] = next();
                me.set_interp[par] = next();
                me.set_interp_e[par] = next();
                for l in 0..LEVELS {
                    me.set_down[par][l] = next();
                    me.set_me[par][l] = next();
                }
            }

            me.set_gpick = next();
            // Escrita dos descritores.
            let dummy = me.pyr[0][0].view;
            let write = |set: vk::DescriptorSet, tex: [vk::ImageView; 8], out: vk::ImageView| {
                let infos: Vec<[vk::DescriptorImageInfo; 1]> = tex
                    .iter()
                    .map(|&v| {
                        [vk::DescriptorImageInfo {
                            sampler: me.sampler,
                            image_view: v,
                            image_layout: vk::ImageLayout::GENERAL,
                        }]
                    })
                    .collect();
                let out_info = [vk::DescriptorImageInfo {
                    sampler: vk::Sampler::null(),
                    image_view: out,
                    image_layout: vk::ImageLayout::GENERAL,
                }];
                let ui_info = [vk::DescriptorImageInfo {
                    sampler: me.sampler,
                    image_view: me.ui.view,
                    image_layout: vk::ImageLayout::GENERAL,
                }];
                let mut writes: Vec<vk::WriteDescriptorSet<'_>> = (0..3)
                    .map(|b| {
                        vk::WriteDescriptorSet::default()
                            .dst_set(set)
                            .dst_binding(b as u32)
                            .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                            .image_info(&infos[b])
                    })
                    .collect();
                writes.push(
                    vk::WriteDescriptorSet::default()
                        .dst_set(set)
                        .dst_binding(3)
                        .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                        .image_info(&out_info),
                );
                writes.push(
                    vk::WriteDescriptorSet::default()
                        .dst_set(set)
                        .dst_binding(4)
                        .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                        .image_info(&ui_info),
                );
                let global_info = [vk::DescriptorImageInfo {
                    sampler: me.sampler,
                    image_view: me.global.view,
                    image_layout: vk::ImageLayout::GENERAL,
                }];
                writes.push(
                    vk::WriteDescriptorSet::default()
                        .dst_set(set)
                        .dst_binding(7)
                        .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                        .image_info(&global_info),
                );
                for (k, b) in [(3usize, 5u32), (4, 6), (5, 8), (6, 9), (7, 10)] {
                    writes.push(
                        vk::WriteDescriptorSet::default()
                            .dst_set(set)
                            .dst_binding(b)
                            .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                            .image_info(&infos[k]),
                    );
                }
                dev.update_descriptor_sets(&writes, &[]);
            };
            for cur in 0..2 {
                let prev = 1 - cur;
                write(
                    me.set_luma[cur],
                    [
                        me.hist[cur].view,
                        dummy,
                        dummy,
                        dummy,
                        dummy,
                        dummy,
                        dummy,
                        dummy,
                    ],
                    me.pyr[cur][0].view,
                );
                write(
                    me.set_luma_e[cur],
                    [
                        me.early[cur].view,
                        dummy,
                        dummy,
                        dummy,
                        dummy,
                        dummy,
                        dummy,
                        dummy,
                    ],
                    me.pyr[cur][0].view,
                );
                write(
                    me.set_gsad[cur],
                    [
                        me.pyr[prev][GLOBAL_LEVEL].view,
                        me.pyr[cur][GLOBAL_LEVEL].view,
                        dummy,
                        dummy,
                        dummy,
                        dummy,
                        dummy,
                        dummy,
                    ],
                    me.gcost.view,
                );
                write(
                    me.set_text[cur],
                    [
                        me.hist[cur].view,
                        me.early[cur].view,
                        dummy,
                        dummy,
                        dummy,
                        dummy,
                        dummy,
                        dummy,
                    ],
                    me.tmask[cur].view,
                );
                for l in 1..LEVELS {
                    write(
                        me.set_down[cur][l],
                        [
                            me.pyr[cur][l - 1].view,
                            dummy,
                            dummy,
                            dummy,
                            dummy,
                            dummy,
                            dummy,
                            dummy,
                        ],
                        me.pyr[cur][l].view,
                    );
                }
                for l in 0..LEVELS {
                    let coarse = if l + 1 < LEVELS {
                        me.flow[l + 1].view
                    } else {
                        dummy
                    };
                    write(
                        me.set_me[cur][l],
                        [
                            me.pyr[prev][l].view,
                            me.pyr[cur][l].view,
                            coarse,
                            me.cpred.view,
                            dummy,
                            dummy,
                            dummy,
                            dummy,
                        ],
                        me.flow[l].view,
                    );
                }
                for (set, colors) in [
                    (me.set_interp[cur], &me.hist),
                    (me.set_interp_e[cur], &me.early),
                ] {
                    write(
                        set,
                        [
                            colors[prev].view,
                            colors[cur].view,
                            me.flow[FINE].view,
                            me.tmask[prev].view,
                            me.tmask[cur].view,
                            me.zhist[prev].view,
                            me.zhist[cur].view,
                            me.tiles.view,
                        ],
                        me.out.view,
                    );
                    let full = [
                        [vk::DescriptorImageInfo {
                            sampler: me.sampler,
                            image_view: me.hist[prev].view,
                            image_layout: vk::ImageLayout::GENERAL,
                        }],
                        [vk::DescriptorImageInfo {
                            sampler: me.sampler,
                            image_view: me.hist[cur].view,
                            image_layout: vk::ImageLayout::GENERAL,
                        }],
                    ];
                    let w: Vec<_> = full
                        .iter()
                        .enumerate()
                        .map(|(k, info)| {
                            vk::WriteDescriptorSet::default()
                                .dst_set(set)
                                .dst_binding(11 + k as u32)
                                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                                .image_info(info)
                        })
                        .collect();
                    dev.update_descriptor_sets(&w, &[]);
                }
                write(
                    me.set_tiles[cur],
                    [
                        me.hist[prev].view,
                        me.hist[cur].view,
                        me.flow[FINE].view,
                        dummy,
                        dummy,
                        me.zhist[prev].view,
                        me.zhist[cur].view,
                        dummy,
                    ],
                    me.tiles.view,
                );
            }

            write(
                me.set_gpick,
                [
                    me.gcost.view,
                    dummy,
                    dummy,
                    dummy,
                    dummy,
                    dummy,
                    dummy,
                    dummy,
                ],
                me.global.view,
            );

            // Pipelines.
            let interp_spv: &[u8] = match variant {
                0 => include_bytes!(concat!(env!("OUT_DIR"), "/interp_rgba8.spv")),
                1 => include_bytes!(concat!(env!("OUT_DIR"), "/interp_rgb10a2.spv")),
                _ => include_bytes!(concat!(env!("OUT_DIR"), "/interp_rgba16f.spv")),
            };
            let codes = [
                spv(include_bytes!(concat!(env!("OUT_DIR"), "/luma.spv"))),
                spv(include_bytes!(concat!(env!("OUT_DIR"), "/down.spv"))),
                spv(include_bytes!(concat!(env!("OUT_DIR"), "/me.spv"))),
                spv(interp_spv),
                spv(include_bytes!(concat!(env!("OUT_DIR"), "/text.spv"))),
                spv(include_bytes!(concat!(env!("OUT_DIR"), "/gsad.spv"))),
                spv(include_bytes!(concat!(env!("OUT_DIR"), "/gpick.spv"))),
                spv(include_bytes!(concat!(env!("OUT_DIR"), "/tiles.spv"))),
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

        if let Err(e) = res {
            me.destroy(d);
            return Err(e);
        }
        log!(
            "interpolação pronta: {}x{} trabalho {work:?} (R/B trocados: {swap_rb}), pirâmide {:?}",
            extent.width,
            extent.height,
            me.pyr[0].iter().map(|i| (i.w, i.h)).collect::<Vec<_>>()
        );
        Ok(Some(me))
    }

    pub unsafe fn destroy(&mut self, d: &DeviceData) {
        let dev = &d.fns;
        if let Some(mut c) = self.cam.take() {
            c.destroy(d);
        }
        for p in self.pipes.drain(..) {
            dev.destroy_pipeline(p, None);
        }
        if self.pool != vk::DescriptorPool::null() {
            dev.destroy_descriptor_pool(self.pool, None);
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
        let imgs = self
            .hist
            .drain(..)
            .chain(self.pyr.iter_mut().flat_map(|v| v.drain(..)))
            .chain(self.flow.drain(..))
            .chain(self.early.drain(..))
            .chain(self.tmask.drain(..))
            .chain(self.zhist.drain(..))
            .collect::<Vec<_>>();
        for i in &imgs {
            destroy_img(d, i);
        }
        if self.out.image != vk::Image::null() {
            destroy_img(d, &self.out);
            self.out.image = vk::Image::null();
        }
        for img in [
            &mut self.ui,
            &mut self.gcost,
            &mut self.global,
            &mut self.cpred,
            &mut self.tiles,
        ] {
            if img.image != vk::Image::null() {
                destroy_img(d, img);
                img.image = vk::Image::null();
            }
        }
    }

    /// Câmera: (quadros estimados, válidos, concordância média) desde a última chamada.
    #[cfg(test)]
    pub fn cam_stat_images(&self) -> Option<[vk::Image; 2]> {
        self.cam.as_ref().map(|c| c.stat_images())
    }

    #[cfg(test)]
    pub fn cam_last(&self) -> Option<[f32; 20]> {
        self.cam.as_ref().and_then(|c| c.last_state())
    }

    pub fn cam_stats(&mut self) -> Option<(u32, u32, f32, [u32; 3])> {
        self.cam.as_mut().and_then(|c| c.take_stats())
    }

    pub fn has_prev(&self) -> bool {
        self.have_prev
    }

    /// Imagem com o quadro real atual, como o jogo o apresentou (com interface).
    pub fn current_final(&self) -> vk::Image {
        if self.ui_valid {
            self.ui.image
        } else {
            self.hist[self.par].image
        }
    }

    /// Cena do quadro atual (sem interface no modo B).
    pub fn current(&self) -> vk::Image {
        self.hist[self.par].image
    }

    /// Quadro final atual com interface, se o histórico guarda só a cena.
    pub fn ui(&self) -> Option<vk::Image> {
        self.ui_valid.then_some(self.ui.image)
    }

    fn depth_ready(&self) -> bool {
        self.have_prev && self.z_valid[self.par] && self.z_valid[self.par ^ 1]
    }

    /// Profundidade (anterior, atual), se válida nos dois quadros.
    /// Fluxo do nível fino (R16G16F, GENERAL) e o tamanho dele.
    #[cfg(test)]
    pub fn flow_image(&self) -> (vk::Image, vk::Extent2D) {
        // ROSE_FSR_REPLAY_FLOW=pred: o campo previsto pela câmera.
        let f = if std::env::var("ROSE_FSR_REPLAY_FLOW").is_ok_and(|v| v == "pred") {
            &self.cpred
        } else {
            &self.flow[FINE]
        };
        (
            f.image,
            vk::Extent2D {
                width: f.w,
                height: f.h,
            },
        )
    }

    pub fn depth_images(&self) -> Option<[vk::Image; 2]> {
        let (c, p) = (self.par, self.par ^ 1);
        (self.z_valid[c] && self.z_valid[p]).then(|| [self.zhist[p].image, self.zhist[c].image])
    }

    /// Cenas cedo (anterior, atual) e máscaras de texto (anterior, atual), se válidas.
    pub fn early_images(&self) -> Option<[vk::Image; 4]> {
        let (c, p) = (self.par, self.par ^ 1);
        (self.early_valid[c] && self.early_valid[p]).then(|| {
            [
                self.early[p].image,
                self.early[c].image,
                self.tmask[p].image,
                self.tmask[c].image,
            ]
        })
    }

    pub fn previous(&self) -> vk::Image {
        self.hist[self.par ^ 1].image
    }

    /// (extent, R/B trocados, variante: 0 = 8 bits, 1 = 10 bits, 2 = fp16).
    pub fn describe(&self) -> (vk::Extent2D, bool, usize) {
        (self.extent, self.swap_rb, self.variant)
    }

    pub fn output(&self) -> vk::Image {
        self.out.image
    }

    /// Vira o quadro: o atual passa a ser o anterior.
    pub fn advance(&mut self) {
        self.par ^= 1;
        self.have_prev = true;
    }

    /// Descarta o histórico (ex.: depois de uma falha).
    pub fn reset(&mut self) {
        self.have_prev = false;
    }

    unsafe fn dispatch(
        &self,
        dev: &ash::Device,
        cmd: vk::CommandBuffer,
        pipe: usize,
        set: vk::DescriptorSet,
        pc: &Pc,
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
        let (gx, gy) = groups(pc.out_size[0] as u32, pc.out_size[1] as u32);
        dev.cmd_dispatch(cmd, gx, gy, 1);
        #[cfg(test)]
        crate::common::prof::mark(
            dev,
            cmd,
            [
                "luma", "down", "me", "interp", "text", "gsad", "gpick", "tiles",
            ][pipe],
        );
    }

    /// Copia `src` (em GENERAL) para `dst` (GENERAL), mesmo formato.
    unsafe fn copy_general(
        &self,
        dev: &ash::Device,
        cmd: vk::CommandBuffer,
        src: vk::Image,
        dst: vk::Image,
    ) {
        let mb = [vk::MemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE)
            .dst_access_mask(vk::AccessFlags::TRANSFER_READ | vk::AccessFlags::TRANSFER_WRITE)];
        dev.cmd_pipeline_barrier(
            cmd,
            vk::PipelineStageFlags::ALL_COMMANDS,
            vk::PipelineStageFlags::TRANSFER,
            vk::DependencyFlags::empty(),
            &mb,
            &[],
            &[],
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
            dst,
            vk::ImageLayout::GENERAL,
            &[vk::ImageCopy {
                src_subresource: sub,
                dst_subresource: sub,
                extent: vk::Extent3D {
                    width: self.extent.width,
                    height: self.extent.height,
                    depth: 1,
                },
                ..Default::default()
            }],
        );
    }

    /// Copia `src` (em PRESENT_SRC_KHR, como um proxy) para `dst` (GENERAL).
    unsafe fn copy_in(
        &self,
        dev: &ash::Device,
        cmd: vk::CommandBuffer,
        src: vk::Image,
        dst: vk::Image,
    ) {
        let range = crate::common::color_range(1);
        let to_src = [vk::ImageMemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::MEMORY_WRITE)
            .dst_access_mask(vk::AccessFlags::TRANSFER_READ)
            .old_layout(vk::ImageLayout::PRESENT_SRC_KHR)
            .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .image(src)
            .subresource_range(range)];
        // Também cobre a leitura anterior de hist[cur] (WAR).
        let mb = [vk::MemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE)
            .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)];
        dev.cmd_pipeline_barrier(
            cmd,
            vk::PipelineStageFlags::ALL_COMMANDS,
            vk::PipelineStageFlags::TRANSFER,
            vk::DependencyFlags::empty(),
            &mb,
            &[],
            &to_src,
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
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            dst,
            vk::ImageLayout::GENERAL,
            &[vk::ImageCopy {
                src_subresource: sub,
                src_offset: vk::Offset3D::default(),
                dst_subresource: sub,
                dst_offset: vk::Offset3D::default(),
                extent: vk::Extent3D {
                    width: self.extent.width,
                    height: self.extent.height,
                    depth: 1,
                },
            }],
        );
        let back = [vk::ImageMemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::TRANSFER_READ)
            .dst_access_mask(vk::AccessFlags::empty())
            .old_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
            .new_layout(vk::ImageLayout::PRESENT_SRC_KHR)
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .image(src)
            .subresource_range(range)];
        dev.cmd_pipeline_barrier(
            cmd,
            vk::PipelineStageFlags::TRANSFER,
            vk::PipelineStageFlags::BOTTOM_OF_PIPE,
            vk::DependencyFlags::empty(),
            &[],
            &[],
            &back,
        );
    }

    /// Grava (num cmd já iniciado) a ingestão do quadro, a pirâmide e a estimativa de movimento.
    /// `scene`: cópia da cena sem interface (modo B), em PRESENT_SRC_KHR como o proxy.
    pub unsafe fn record_frame(
        &mut self,
        dev: &ash::Device,
        cmd: vk::CommandBuffer,
        proxy: vk::Image,
        scene: Option<vk::Image>,
        early: Option<vk::Image>,
        depth: Option<vk::Image>,
    ) {
        let cur = self.par;
        if !self.initialized {
            let all: Vec<vk::Image> = self
                .hist
                .iter()
                .chain(self.pyr.iter().flatten())
                .chain(self.flow.iter())
                .chain(std::iter::once(&self.out))
                .chain(std::iter::once(&self.ui))
                .chain(std::iter::once(&self.gcost))
                .chain(std::iter::once(&self.global))
                .chain(std::iter::once(&self.cpred))
                .chain(std::iter::once(&self.tiles))
                .chain(self.zhist.iter())
                .chain(self.early.iter())
                .chain(self.tmask.iter())
                .map(|i| i.image)
                .chain(self.cam.iter().flat_map(|c| c.images()))
                .collect();
            let barriers: Vec<vk::ImageMemoryBarrier<'_>> = all
                .iter()
                .map(|&img| {
                    vk::ImageMemoryBarrier::default()
                        .old_layout(vk::ImageLayout::UNDEFINED)
                        .new_layout(vk::ImageLayout::GENERAL)
                        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .dst_access_mask(
                            vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE,
                        )
                        .image(img)
                        .subresource_range(crate::common::color_range(1))
                })
                .collect();
            dev.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::TOP_OF_PIPE,
                vk::PipelineStageFlags::ALL_COMMANDS,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &barriers,
            );
            self.initialized = true;
        }

        // 1. ingestão: cena (modo B) ou o proxy -> hist[cur]; no modo B o proxy
        //    (quadro final com interface) -> ui.
        let hist_img = self.hist[cur].image;
        self.copy_in(dev, cmd, scene.unwrap_or(proxy), hist_img);
        self.ui_valid = scene.is_some();
        if scene.is_some() {
            let ui = self.ui.image;
            self.copy_in(dev, cmd, proxy, ui);
        }
        let early = early.filter(|_| scene.is_some());
        if let Some(e) = early {
            let dst = self.early[cur].image;
            self.copy_in(dev, cmd, e, dst);
        }
        self.early_valid[cur] = early.is_some();
        // Profundidade (R32F em GENERAL, escrita na fila do jogo).
        let depth = depth.filter(|_| self.depth_on);
        if let Some(z) = depth {
            let dst = self.zhist[cur].image;
            self.copy_general(dev, cmd, z, dst);
        }
        self.z_valid[cur] = depth.is_some();
        compute_barrier(dev, cmd);

        // 1b. máscara de texto do mundo (cena completa vs cena cedo)
        self.text_valid[cur] = early.is_some();
        if early.is_some() {
            self.dispatch(
                dev,
                cmd,
                4,
                self.set_text[cur],
                &Pc {
                    out_size: [self.extent.width as i32, self.extent.height as i32],
                    i: [self.swap_rb as i32, 0, 0, 0],
                    ..Default::default()
                },
            );
        }

        // 2. pirâmide de luminância
        let p0 = &self.pyr[cur][0];
        self.dispatch(
            dev,
            cmd,
            0,
            // A estimativa de movimento usa a cena limpa, quando há.
            if early.is_some() {
                self.set_luma_e[cur]
            } else {
                self.set_luma[cur]
            },
            &Pc {
                out_size: [p0.w as i32, p0.h as i32],
                in_size: [self.extent.width as i32, self.extent.height as i32],
                i: [self.swap_rb as i32, 0, 0, 0],
                ..Default::default()
            },
        );
        compute_barrier(dev, cmd);
        for l in 1..LEVELS {
            let (o, i) = (&self.pyr[cur][l], &self.pyr[cur][l - 1]);
            self.dispatch(
                dev,
                cmd,
                1,
                self.set_down[cur][l],
                &Pc {
                    out_size: [o.w as i32, o.h as i32],
                    in_size: [i.w as i32, i.h as i32],
                    ..Default::default()
                },
            );
            compute_barrier(dev, cmd);
        }

        // 3. estimativa de movimento (grosso -> fino), com o movimento global antes
        self.cam_ready = false;
        if self.have_prev {
            let top = &self.pyr[cur][GLOBAL_LEVEL];
            self.dispatch(
                dev,
                cmd,
                5,
                self.set_gsad[cur],
                &Pc {
                    // Um grupo (8x8) por deslocamento.
                    out_size: [GLOBAL_N as i32 * 8, 8],
                    in_size: [top.w as i32, top.h as i32],
                    i: [GLOBAL_RX, GLOBAL_RY, 0, 0],
                    ..Default::default()
                },
            );
            compute_barrier(dev, cmd);
            self.dispatch(
                dev,
                cmd,
                6,
                self.set_gpick,
                &Pc {
                    out_size: [1, 1],
                    in_size: [top.w as i32, top.h as i32],
                    i: [GLOBAL_RX, GLOBAL_RY, 0, 0],
                    ..Default::default()
                },
            );
            compute_barrier(dev, cmd);
            // 3b. câmera prevista (anterior ou pelo global): candidato da busca
            let predict = self.cam_on && self.z_valid[cur];
            if let Some(c) = self.cam.as_mut().filter(|_| self.cam_on) {
                if predict {
                    let scale = self.extent.width as f32 / self.flow[FINE].w as f32;
                    c.record_predict(dev, cmd, cur, scale, self.depth_rev);
                } else {
                    c.invalidate(dev, cmd);
                }
            }
            for l in (FINE..LEVELS).rev() {
                let f = &self.flow[l];
                let coarse = if l + 1 < LEVELS {
                    (self.flow[l + 1].w, self.flow[l + 1].h)
                } else {
                    (1, 1)
                };
                let p = &ME[l];
                self.dispatch(
                    dev,
                    cmd,
                    2,
                    self.set_me[cur][l],
                    &Pc {
                        out_size: [f.w as i32, f.h as i32],
                        in_size: [coarse.0 as i32, coarse.1 as i32],
                        f: [p.step, LAMBDA_SMOOTH, LAMBDA_ZERO, p.spacing],
                        i: [p.radius, (l + 1 < LEVELS) as i32, p.patch, (l == 0) as i32],
                        j: [
                            (predict && *CAM_PRED_ME && l >= CAM_PRED_LEVEL) as i32,
                            0,
                            0,
                            0,
                        ],
                    },
                );
                compute_barrier(dev, cmd);
            }
            // 4. vetores de frente/fundo por bloco (precisa da profundidade dos dois quadros)
            if self.depth_ready() {
                let f0 = &self.flow[FINE];
                self.dispatch(
                    dev,
                    cmd,
                    7,
                    self.set_tiles[cur],
                    &Pc {
                        // Um grupo (8x8) por bloco.
                        out_size: [8 * (self.tiles.w / 2) as i32, 8 * self.tiles.h as i32],
                        in_size: [f0.w as i32, f0.h as i32],
                        f: [0.0, self.extent.width as f32 / f0.w as f32, 0.0, ERR_THRESH],
                        j: [1, self.depth_rev as i32, 0, 0],
                        ..Default::default()
                    },
                );
                compute_barrier(dev, cmd);
                // 5. câmera (cores da cena cedo, se houver nos dois quadros)
                if self.cam_on
                    && let Some(c) = self.cam.as_mut()
                {
                    let early_both = self.early_valid[cur] && self.early_valid[cur ^ 1];
                    let scale = self.extent.width as f32 / f0.w as f32;
                    c.record_fit(dev, cmd, cur, early_both, scale, self.depth_rev);
                    self.cam_ready = true;
                }
            }
        }
    }

    /// Grava (num cmd já iniciado) a geração do quadro no instante t em `output()`.
    pub unsafe fn record_interp(&self, dev: &ash::Device, cmd: vk::CommandBuffer, t: f32) {
        // A cópia anterior de `out` (leitura) precisa terminar antes de escrevermos.
        mem_barrier(
            dev,
            cmd,
            vk::PipelineStageFlags::ALL_COMMANDS,
            vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE,
            vk::PipelineStageFlags::COMPUTE_SHADER,
            vk::AccessFlags::SHADER_READ | vk::AccessFlags::SHADER_WRITE,
        );
        let cur = self.par;
        let f0 = &self.flow[FINE];
        if let Some(c) = self.cam.as_ref() {
            if self.cam_ready {
                c.record_splat(dev, cmd, cur, t, self.depth_rev);
            }
            dev.cmd_bind_descriptor_sets(
                cmd,
                vk::PipelineBindPoint::COMPUTE,
                self.layout,
                1,
                &[c.set_interp],
                &[],
            );
        }
        // Camada de brilho: com as cenas cedo dos dois quadros, a geração usa
        // a cena sem brilho/partículas e soma o brilho à parte (GLOW_SPLIT).
        let text = self.text_valid[cur] && self.text_valid[cur ^ 1];
        let split = text && *GLOW_SPLIT;
        self.dispatch(
            dev,
            cmd,
            3,
            if split {
                self.set_interp_e[cur]
            } else {
                self.set_interp[cur]
            },
            &Pc {
                out_size: [self.extent.width as i32, self.extent.height as i32],
                in_size: [f0.w as i32, f0.h as i32],
                f: [
                    t,
                    self.extent.width as f32 / f0.w as f32,
                    STATIC_THRESH,
                    ERR_THRESH,
                ],
                i: [
                    self.debug,
                    self.swap_rb as i32,
                    self.ui_valid as i32,
                    text as i32,
                ],
                j: [
                    self.depth_ready() as i32,
                    self.depth_rev as i32,
                    (split as i32) << 1,
                    self.cam_ready as i32,
                ],
            },
        );
    }
}
