//! Dump de quadros para desenvolvimento (anterior / gerado / atual, em PPM):
//!
//! * `ROSE_FSR_DUMP=N`: na N-ésima geração -> ~/.cache/rose-fsr/dump-*.ppm
//! * `ROSE_FSR_DUMP=every:S`: a cada S segundos -> ~/.cache/rose-fsr/dumps/NNN-*.ppm,
//!   mantendo os 8 últimos trios.
//!
//! A gravação em disco roda numa thread separada.

use crate::common;
use crate::state::DeviceData;
use ash::vk;
use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub enum Mode {
    Once(u64),
    Every(Duration),
}

const KEEP: u32 = 8;

pub fn mode() -> Option<&'static Mode> {
    static M: std::sync::OnceLock<Option<Mode>> = std::sync::OnceLock::new();
    M.get_or_init(|| {
        let v = std::env::var("ROSE_FSR_DUMP").ok()?;
        let v = v.trim();
        if let Some(secs) = v.strip_prefix("every:") {
            let s: f64 = secs.trim().parse().ok()?;
            Some(Mode::Every(Duration::from_secs_f64(s.max(1.0))))
        } else {
            Some(Mode::Once(v.parse().ok()?))
        }
    })
    .as_ref()
}

/// Decide quando fazer o dump e com que nome.
#[derive(Default)]
pub struct Trigger {
    last: Option<Instant>,
}

/// Global: swapchains recriados continuam a numeração.
static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

impl Trigger {
    /// Prefixo do caminho dos arquivos, se este quadro gerado deve ser salvo.
    pub fn check(&mut self, generated: u64) -> Option<PathBuf> {
        match mode()? {
            Mode::Once(n) => (*n == generated).then(|| dir().join("dump")),
            Mode::Every(every) => {
                let now = Instant::now();
                let due = match self.last {
                    None => true,
                    Some(l) => now.duration_since(l) >= *every,
                };
                if !due {
                    return None;
                }
                self.last = Some(now);
                let d = dir().join("dumps");
                let _ = std::fs::create_dir_all(&d);
                let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if seq >= KEEP {
                    let old = seq - KEEP;
                    for n in [
                        "0-prev",
                        "1-gen",
                        "2-cur",
                        "3-ui",
                        "4-early-prev",
                        "5-early-cur",
                        "8-next",
                        "9-early-next",
                    ] {
                        let _ = std::fs::remove_file(d.join(format!("{old:03}-{n}.ppm")));
                    }
                    for n in ["6-depth-prev", "7-depth-cur", "10-depth-next"] {
                        let _ = std::fs::remove_file(d.join(format!("{old:03}-{n}.pfm")));
                    }
                }
                Some(d.join(format!("{seq:03}")))
            }
        }
    }
}

fn dir() -> PathBuf {
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .unwrap_or_else(std::env::temp_dir)
        .join("rose-fsr")
}

/// Copia as imagens (em GENERAL) para memória do host e grava os arquivos.
/// Só grava e envia a cópia na fila própria (com o lock dela); a espera pela
/// GPU, a leitura e a gravação em disco ficam numa thread separada, para não
/// travar a apresentação. A ordem da fila garante que a cópia lê as imagens
/// antes de qualquer trabalho enviado depois.
#[allow(clippy::too_many_arguments)]
pub unsafe fn dump(
    d: &DeviceData,
    queue: vk::Queue,
    lock: &std::sync::Mutex<()>,
    family: u32,
    images: &[(vk::Image, &str)],
    prefix: PathBuf,
    extent: vk::Extent2D,
    swap_rb: bool,
    variant: usize,
) -> Result<Option<std::thread::JoinHandle<()>>, vk::Result> {
    if variant > 1 {
        log!("dump: formato fp16 não suportado");
        return Ok(None);
    }
    let dev = &d.fns;
    let (w, h) = (extent.width as usize, extent.height as usize);
    let size = (w * h * 4) as u64;
    let n = images.len() as u64;

    let buf = dev.create_buffer(
        &vk::BufferCreateInfo::default()
            .size(size * n)
            .usage(vk::BufferUsageFlags::TRANSFER_DST)
            .sharing_mode(vk::SharingMode::EXCLUSIVE),
        None,
    )?;
    let req = dev.get_buffer_memory_requirements(buf);
    // Memória "cached" para leitura pela CPU (a não-cached é muito lenta de ler).
    let find = |want: vk::MemoryPropertyFlags| {
        (0..d.mem_props.memory_type_count).find(|&i| {
            req.memory_type_bits & (1 << i) != 0
                && d.mem_props.memory_types[i as usize]
                    .property_flags
                    .contains(want)
        })
    };
    let mt = find(vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_CACHED)
        .or_else(|| {
            find(vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT)
        })
        .ok_or(vk::Result::ERROR_OUT_OF_HOST_MEMORY)?;
    let coherent = d.mem_props.memory_types[mt as usize]
        .property_flags
        .contains(vk::MemoryPropertyFlags::HOST_COHERENT);
    let mem = dev.allocate_memory(
        &vk::MemoryAllocateInfo::default()
            .allocation_size(req.size)
            .memory_type_index(mt),
        None,
    )?;
    dev.bind_buffer_memory(buf, mem, 0)?;
    let (pool, cmds) = common::create_commands(d, family, 1)?;
    let cmd = cmds[0];
    let fence = dev.create_fence(&vk::FenceCreateInfo::default(), None)?;

    dev.begin_command_buffer(cmd, &vk::CommandBufferBeginInfo::default())?;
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
        &[],
    );
    for (k, (img, _)) in images.iter().enumerate() {
        let region = vk::BufferImageCopy {
            buffer_offset: size * k as u64,
            buffer_row_length: 0,
            buffer_image_height: 0,
            image_subresource: vk::ImageSubresourceLayers {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                mip_level: 0,
                base_array_layer: 0,
                layer_count: 1,
            },
            image_offset: vk::Offset3D::default(),
            image_extent: vk::Extent3D {
                width: extent.width,
                height: extent.height,
                depth: 1,
            },
        };
        dev.cmd_copy_image_to_buffer(cmd, *img, vk::ImageLayout::GENERAL, buf, &[region]);
    }
    let hb = [vk::MemoryBarrier::default()
        .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
        .dst_access_mask(vk::AccessFlags::HOST_READ)];
    dev.cmd_pipeline_barrier(
        cmd,
        vk::PipelineStageFlags::TRANSFER,
        vk::PipelineStageFlags::HOST,
        vk::DependencyFlags::empty(),
        &hb,
        &[],
        &[],
    );
    dev.end_command_buffer(cmd)?;
    let cb = [cmd];
    {
        let _g = lock.lock().unwrap_or_else(|e| e.into_inner());
        dev.queue_submit(
            queue,
            &[vk::SubmitInfo::default().command_buffers(&cb)],
            fence,
        )?;
    }
    let dev = dev.clone();
    let names: Vec<String> = images.iter().map(|(_, n)| n.to_string()).collect();
    let join = std::thread::Builder::new()
        .name("rose-fsr-dump".into())
        .spawn(move || {
            let raw = (|| -> Result<Vec<u8>, vk::Result> {
                dev.wait_for_fences(&[fence], true, u64::MAX)?;
                let total = size * n;
                let ptr = dev.map_memory(mem, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty())?
                    as *const u8;
                if !coherent {
                    dev.invalidate_mapped_memory_ranges(&[vk::MappedMemoryRange::default()
                        .memory(mem)
                        .offset(0)
                        .size(vk::WHOLE_SIZE)])?;
                }
                let raw = std::slice::from_raw_parts(ptr, total as usize).to_vec();
                dev.unmap_memory(mem);
                Ok(raw)
            })();
            dev.destroy_fence(fence, None);
            dev.free_command_buffers(pool, &cmds);
            dev.destroy_command_pool(pool, None);
            dev.destroy_buffer(buf, None);
            dev.free_memory(mem, None);
            match raw {
                Ok(raw) => write_files(raw, names, prefix, w, h, swap_rb, variant),
                Err(e) => log!("dump: leitura falhou: {e:?}"),
            }
        })
        .ok();
    Ok(join)
}

fn write_files(
    raw: Vec<u8>,
    names: Vec<String>,
    prefix: PathBuf,
    w: usize,
    h: usize,
    swap_rb: bool,
    variant: usize,
) {
    let size = w * h * 4;
    let mut rgbs: Vec<Vec<u8>> = Vec::new();
    for (k, name) in names.iter().enumerate() {
        let px = &raw[size * k..size * (k + 1)];
        if name.contains("flow") {
            // Fluxo (R16G16F) cru, para análise offline.
            let file = prefix.with_file_name(format!(
                "{}-{name}.rg16f",
                prefix
                    .file_name()
                    .map(|f| f.to_string_lossy().into_owned())
                    .unwrap_or_default()
            ));
            if let Err(e) = std::fs::write(&file, px) {
                log!("dump: falha ao gravar {}: {e}", file.display());
            }
            continue;
        }
        if name.contains("depth") {
            // Profundidade R32F: PFM em tons de cinza (float cru, linhas de baixo para cima).
            let file = prefix.with_file_name(format!(
                "{}-{name}.pfm",
                prefix
                    .file_name()
                    .map(|f| f.to_string_lossy().into_owned())
                    .unwrap_or_default()
            ));
            let res = std::fs::File::create(&file).and_then(|mut f| {
                write!(f, "Pf\n{w} {h}\n-1.0\n")?;
                for y in (0..h).rev() {
                    f.write_all(&px[y * w * 4..(y + 1) * w * 4])?;
                }
                Ok(())
            });
            if let Err(e) = res {
                log!("dump: falha ao gravar {}: {e}", file.display());
            }
            continue;
        }
        let mut rgb = Vec::with_capacity(w * h * 3);
        for p in px.as_chunks::<4>().0 {
            let (r, g, b) = if variant == 0 {
                (p[0], p[1], p[2])
            } else {
                let v = u32::from_le_bytes(*p);
                let c8 = |s: u32| (((v >> s) & 0x3ff) >> 2) as u8;
                (c8(0), c8(10), c8(20))
            };
            if swap_rb {
                rgb.extend_from_slice(&[b, g, r]);
            } else {
                rgb.extend_from_slice(&[r, g, b]);
            }
        }
        let file = prefix.with_file_name(format!(
            "{}-{name}.ppm",
            prefix
                .file_name()
                .map(|f| f.to_string_lossy().into_owned())
                .unwrap_or_default()
        ));
        let res = std::fs::File::create(&file).and_then(|mut f| {
            write!(f, "P6\n{w} {h}\n255\n")?;
            f.write_all(&rgb)
        });
        if let Err(e) = res {
            log!("dump: falha ao gravar {}: {e}", file.display());
        }
        rgbs.push(rgb);
    }
    // Fração de pixels que mudaram entre anterior e atual (ajuda a escolher dumps com movimento).
    let diff = |a: &[u8], b: &[u8]| {
        let n = a
            .as_chunks::<3>()
            .0
            .iter()
            .zip(b.as_chunks::<3>().0)
            .filter(|(a, b)| a.iter().zip(b.iter()).any(|(x, y)| x.abs_diff(*y) > 2))
            .count();
        n as f64 / (w * h) as f64 * 100.0
    };
    let ui = if rgbs.len() >= 4 {
        format!(", interface {:.1}%", diff(&rgbs[2], &rgbs[3]))
    } else {
        String::new()
    };
    let moved = if rgbs.len() >= 3 {
        let changed = rgbs[0]
            .as_chunks::<3>()
            .0
            .iter()
            .zip(rgbs[2].as_chunks::<3>().0)
            .filter(|(a, b)| a.iter().zip(b.iter()).any(|(x, y)| x.abs_diff(*y) > 4))
            .count();
        changed as f64 / (w * h) as f64 * 100.0
    } else {
        0.0
    };
    if rgbs.len() < 3 {
        log!(
            "dump: {}-*-next gravado (quadro real seguinte)",
            prefix.display()
        );
        return;
    }
    log!(
        "dump: {}-* gravado ({moved:.1}% dos pixels mudaram{ui})",
        prefix.display()
    );
}
