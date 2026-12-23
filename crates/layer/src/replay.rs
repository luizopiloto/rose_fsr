//! Replay offline da interpolação: roda os shaders da camada sobre um par de
//! quadros salvos (PPM), sem jogo e sem janela.
//!
//! ```text
//! ROSE_FSR_REPLAY=~/.cache/rose-fsr/dumps/003 [ROSE_FSR_REPLAY_OUT=/tmp/x] [ROSE_FSR_DEBUG=1] \
//!     cargo test --release -p rose-fsr-layer replay -- --ignored --nocapture
//! ```
//! Lê `<prefixo>-0-prev.ppm` e `<prefixo>-2-cur.ppm`, grava `<saída>-{0-prev,1-gen,2-cur}.ppm`.

use crate::interp::Interp;
use crate::state::{DeviceData, InstanceData, OwnQueue};
use ash::vk;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// PFM em tons de cinza ("Pf", little-endian, linhas de baixo para cima) -> bytes R32F.
fn read_pfm(p: &str) -> (u32, u32, Vec<u8>) {
    let data = std::fs::read(p).unwrap_or_else(|e| panic!("{p}: {e}"));
    let mut fields = Vec::new();
    let mut i = 0;
    while fields.len() < 4 {
        while data[i].is_ascii_whitespace() {
            i += 1;
        }
        let s = i;
        while !data[i].is_ascii_whitespace() {
            i += 1;
        }
        fields.push(String::from_utf8_lossy(&data[s..i]).into_owned());
    }
    i += 1;
    assert_eq!(fields[0], "Pf");
    let w: u32 = fields[1].parse().unwrap();
    let h: u32 = fields[2].parse().unwrap();
    let row = (w * 4) as usize;
    let body = &data[i..];
    let mut out = Vec::with_capacity(row * h as usize);
    for y in (0..h as usize).rev() {
        out.extend_from_slice(&body[y * row..(y + 1) * row]);
    }
    (w, h, out)
}

fn read_ppm(p: &str) -> (u32, u32, Vec<u8>) {
    let data = std::fs::read(p).unwrap_or_else(|e| panic!("{p}: {e}"));
    // "P6\n<w> <h>\n255\n"
    let mut fields = Vec::new();
    let mut i = 0;
    while fields.len() < 4 {
        while data[i].is_ascii_whitespace() {
            i += 1;
        }
        let s = i;
        while !data[i].is_ascii_whitespace() {
            i += 1;
        }
        fields.push(String::from_utf8_lossy(&data[s..i]).into_owned());
    }
    i += 1;
    assert_eq!(fields[0], "P6");
    let w: u32 = fields[1].parse().unwrap();
    let h: u32 = fields[2].parse().unwrap();
    // Para B8G8R8A8 na memória: B, G, R, A.
    let mut bgra = Vec::with_capacity((w * h * 4) as usize);
    for px in data[i..].as_chunks::<3>().0 {
        bgra.extend_from_slice(&[px[2], px[1], px[0], 255]);
    }
    (w, h, bgra)
}

struct Gpu {
    d: DeviceData,
    queue: vk::Queue,
    pool: vk::CommandPool,
}

impl Gpu {
    unsafe fn submit(&self, f: impl FnOnce(vk::CommandBuffer)) {
        let dev = &self.d.fns;
        let cmd = dev
            .allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(self.pool)
                    .level(vk::CommandBufferLevel::PRIMARY)
                    .command_buffer_count(1),
            )
            .unwrap()[0];
        dev.begin_command_buffer(cmd, &vk::CommandBufferBeginInfo::default())
            .unwrap();
        f(cmd);
        dev.end_command_buffer(cmd).unwrap();
        let cb = [cmd];
        dev.queue_submit(
            self.queue,
            &[vk::SubmitInfo::default().command_buffers(&cb)],
            vk::Fence::null(),
        )
        .unwrap();
        dev.queue_wait_idle(self.queue).unwrap();
        dev.free_command_buffers(self.pool, &cb);
    }

    /// Imagem no papel do proxy do jogo, já em PRESENT_SRC com o conteúdo do PPM.
    unsafe fn proxy(&self, w: u32, h: u32, bgra: &[u8]) -> vk::Image {
        self.image(
            w,
            h,
            bgra,
            vk::Format::B8G8R8A8_UNORM,
            vk::ImageLayout::PRESENT_SRC_KHR,
        )
    }

    unsafe fn image(
        &self,
        w: u32,
        h: u32,
        bytes: &[u8],
        format: vk::Format,
        layout: vk::ImageLayout,
    ) -> vk::Image {
        let bgra = bytes;
        let d = &self.d;
        let dev = &d.fns;
        let img = dev
            .create_image(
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
                    .usage(
                        vk::ImageUsageFlags::TRANSFER_DST
                            | vk::ImageUsageFlags::TRANSFER_SRC
                            | vk::ImageUsageFlags::SAMPLED,
                    ),
                None,
            )
            .unwrap();
        let req = dev.get_image_memory_requirements(img);
        let mem = dev
            .allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(req.size)
                    .memory_type_index(
                        d.memory_type(req.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL)
                            .unwrap(),
                    ),
                None,
            )
            .unwrap();
        dev.bind_image_memory(img, mem, 0).unwrap();

        let buf = dev
            .create_buffer(
                &vk::BufferCreateInfo::default()
                    .size(bgra.len() as u64)
                    .usage(vk::BufferUsageFlags::TRANSFER_SRC),
                None,
            )
            .unwrap();
        let breq = dev.get_buffer_memory_requirements(buf);
        let bmem = dev
            .allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(breq.size)
                    .memory_type_index(
                        d.memory_type(
                            breq.memory_type_bits,
                            vk::MemoryPropertyFlags::HOST_VISIBLE
                                | vk::MemoryPropertyFlags::HOST_COHERENT,
                        )
                        .unwrap(),
                    ),
                None,
            )
            .unwrap();
        dev.bind_buffer_memory(buf, bmem, 0).unwrap();
        let ptr = dev
            .map_memory(bmem, 0, breq.size, vk::MemoryMapFlags::empty())
            .unwrap() as *mut u8;
        std::ptr::copy_nonoverlapping(bgra.as_ptr(), ptr, bgra.len());
        dev.unmap_memory(bmem);

        let range = crate::common::color_range(1);
        self.submit(|cmd| {
            let b = |old, new| {
                vk::ImageMemoryBarrier::default()
                    .src_access_mask(vk::AccessFlags::MEMORY_WRITE)
                    .dst_access_mask(vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE)
                    .old_layout(old)
                    .new_layout(new)
                    .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .image(img)
                    .subresource_range(range)
            };
            dev.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::ALL_COMMANDS,
                vk::PipelineStageFlags::ALL_COMMANDS,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[b(
                    vk::ImageLayout::UNDEFINED,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                )],
            );
            dev.cmd_copy_buffer_to_image(
                cmd,
                buf,
                img,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &[vk::BufferImageCopy {
                    image_subresource: vk::ImageSubresourceLayers {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        mip_level: 0,
                        base_array_layer: 0,
                        layer_count: 1,
                    },
                    image_extent: vk::Extent3D {
                        width: w,
                        height: h,
                        depth: 1,
                    },
                    ..Default::default()
                }],
            );
            dev.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::ALL_COMMANDS,
                vk::PipelineStageFlags::ALL_COMMANDS,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[b(vk::ImageLayout::TRANSFER_DST_OPTIMAL, layout)],
            );
        });
        img
    }
}

unsafe fn setup() -> (Gpu, ash::Device) {
    let entry = ash::Entry::load().expect("libvulkan");
    // Descartar o Entry descarrega a libvulkan: fica vivo até o fim do processo.
    let entry: &'static ash::Entry = Box::leak(Box::new(entry));
    let app = vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_1);
    let instance = entry
        .create_instance(
            &vk::InstanceCreateInfo::default().application_info(&app),
            None,
        )
        .unwrap();
    let phys = instance.enumerate_physical_devices().unwrap()[0];
    let prio = [1.0];
    let qci = [vk::DeviceQueueCreateInfo::default()
        .queue_family_index(0)
        .queue_priorities(&prio)];
    let exts = [ash::khr::swapchain::NAME.as_ptr()];
    let device = instance
        .create_device(
            phys,
            &vk::DeviceCreateInfo::default()
                .queue_create_infos(&qci)
                .enabled_extension_names(&exts),
            None,
        )
        .unwrap();
    let queue = device.get_device_queue(0, 0);
    let gipa = entry.static_fn().get_instance_proc_addr;
    let ih = instance.handle();
    let surface =
        ash::khr::surface::InstanceFn::load(|n| std::mem::transmute(gipa(ih, n.as_ptr())));
    let gdpa = instance.fp_v1_0().get_device_proc_addr;
    let dh = device.handle();
    let swap = ash::khr::swapchain::DeviceFn::load(|n| std::mem::transmute(gdpa(dh, n.as_ptr())));
    let mem_props = instance.get_physical_device_memory_properties(phys);
    let inst = Arc::new(InstanceData {
        handle: ih,
        next_gipa: gipa,
        fns: instance.clone(),
        surface,
    });
    let d = DeviceData {
        handle: dh,
        physical: phys,
        instance: inst,
        next_gdpa: gdpa,
        fns: device.clone(),
        swap,
        set_loader_data: None,
        mem_props,
        queue_families: Mutex::new(HashMap::new()),
        swapchains: Mutex::new(HashMap::new()),
        own_queue: Some(OwnQueue {
            queue,
            family: 0,
            lock: Mutex::new(()),
        }),
        game_families: vec![0],
    };
    let pool = device
        .create_command_pool(
            &vk::CommandPoolCreateInfo::default()
                .queue_family_index(0)
                .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER),
            None,
        )
        .unwrap();
    let device2 = device.clone();
    (Gpu { d, queue, pool }, device2)
}

#[test]
#[ignore]
fn replay() {
    let Ok(prefix) = std::env::var("ROSE_FSR_REPLAY") else {
        eprintln!("defina ROSE_FSR_REPLAY=<prefixo dos PPM>");
        return;
    };
    let out = std::env::var("ROSE_FSR_REPLAY_OUT").unwrap_or_else(|_| format!("{prefix}-replay"));
    let debug: u32 = std::env::var("ROSE_FSR_DEBUG")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let t: f32 = std::env::var("ROSE_FSR_REPLAY_T")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0.5);
    let (w, h, prev) = read_ppm(&format!("{prefix}-0-prev.ppm"));
    // ROSE_FSR_REPLAY_NEXT=1: interpola do anterior para o seguinte ("-next",
    // sem interface); o "-2-cur" do dump é o gabarito do quadro do meio.
    let next = std::env::var("ROSE_FSR_REPLAY_NEXT").is_ok_and(|v| v == "1");
    let name = |cur: &'static str, nxt: &'static str| if next { nxt } else { cur };
    let (w2, h2, cur) = read_ppm(&format!("{prefix}-{}.ppm", name("2-cur", "8-next")));
    assert_eq!((w, h), (w2, h2));

    unsafe {
        let (gpu, device) = setup();

        let extent = vk::Extent2D {
            width: w,
            height: h,
        };
        let mut it = Interp::new(&gpu.d, vk::Format::B8G8R8A8_UNORM, extent, debug)
            .unwrap()
            .expect("interp");
        let p_img = gpu.proxy(w, h, &prev);
        let c_img = gpu.proxy(w, h, &cur);
        // Modo B: <prefixo>-3-ui.ppm (quadro final com interface), se existir.
        let load = |suffix: &str| {
            let path = format!("{prefix}-{suffix}.ppm");
            std::path::Path::new(&path).exists().then(|| {
                let (w3, h3, px) = read_ppm(&path);
                assert_eq!((w, h), (w3, h3));
                gpu.proxy(w, h, &px)
            })
        };
        let ui_img = if next { None } else { load("3-ui") };
        // Modo cedo: cenas do primeiro resolve.
        let early_prev = load("4-early-prev");
        let early_cur = load(name("5-early-cur", "9-early-next"));
        // Profundidade (R32F).
        let load_z = |suffix: &str| {
            let path = format!("{prefix}-{suffix}.pfm");
            std::path::Path::new(&path).exists().then(|| {
                let (w3, h3, px) = read_pfm(&path);
                assert_eq!((w, h), (w3, h3));
                gpu.image(w, h, &px, vk::Format::R32_SFLOAT, vk::ImageLayout::GENERAL)
            })
        };
        let z_prev = load_z("6-depth-prev");
        let z_cur = load_z(name("7-depth-cur", "10-depth-next"));

        // ROSE_FSR_REPLAY_PRIME=<prefixo>: o "-4-early-prev"/"-6-depth-prev"
        // dele entra antes do par (o quadro anterior a "prev"), para a câmera
        // prevista ter a estimativa do quadro anterior.
        if let Ok(pp) = std::env::var("ROSE_FSR_REPLAY_PRIME") {
            let (w0, h0, px) = read_ppm(&format!("{pp}-4-early-prev.ppm"));
            assert_eq!((w, h), (w0, h0));
            let e0 = gpu.proxy(w, h, &px);
            let (_, _, z) = read_pfm(&format!("{pp}-6-depth-prev.pfm"));
            let z0 = gpu.image(w, h, &z, vk::Format::R32_SFLOAT, vk::ImageLayout::GENERAL);
            gpu.submit(|cmd| it.record_frame(&gpu.d.fns, cmd, e0, Some(e0), Some(e0), Some(z0)));
            it.advance();
        }
        gpu.submit(|cmd| {
            it.record_frame(
                &gpu.d.fns,
                cmd,
                p_img,
                early_prev.map(|_| p_img),
                early_prev,
                z_prev,
            )
        });
        if let Some(e) = it.cam_last() {
            eprintln!(
                "câmera (prime): válida {} concordância {:.0}%",
                e[15],
                e[16] * 100.0
            );
        }
        it.advance();
        let prof = std::env::var("ROSE_FSR_REPLAY_PROF").is_ok_and(|v| v == "1");
        if prof {
            let pool = gpu
                .d
                .fns
                .create_query_pool(
                    &vk::QueryPoolCreateInfo::default()
                        .query_type(vk::QueryType::TIMESTAMP)
                        .query_count(crate::common::prof::MAX),
                    None,
                )
                .unwrap();
            crate::common::prof::P.with(|p| {
                *p.borrow_mut() = Some(crate::common::prof::Prof {
                    pool,
                    names: Vec::new(),
                })
            });
        }
        let tm = Instant::now();
        let c_scene = if next {
            early_cur.map(|_| c_img)
        } else {
            ui_img.map(|_| c_img)
        };
        gpu.submit(|cmd| {
            crate::common::prof::begin(&gpu.d.fns, cmd);
            it.record_frame(
                &gpu.d.fns,
                cmd,
                ui_img.unwrap_or(c_img),
                c_scene,
                early_cur,
                z_cur,
            )
        });
        let ta = tm.elapsed();
        let prof_report = |what: &str| {
            crate::common::prof::P.with(|p| {
                let Some(p) = p.borrow().as_ref().map(|p| (p.pool, p.names.clone())) else {
                    return;
                };
                let (pool, names) = p;
                let mut v = vec![0u64; names.len()];
                gpu.d
                    .fns
                    .get_query_pool_results(
                        pool,
                        0,
                        &mut v,
                        vk::QueryResultFlags::TYPE_64 | vk::QueryResultFlags::WAIT,
                    )
                    .unwrap();
                let period = gpu
                    .d
                    .instance
                    .fns
                    .get_physical_device_properties(gpu.d.physical)
                    .limits
                    .timestamp_period as f64
                    / 1e6;
                let mut sum: Vec<(&str, f64, u32)> = Vec::new();
                for k in 1..names.len() {
                    let ms = v[k].wrapping_sub(v[k - 1]) as f64 * period;
                    match sum.iter_mut().find(|e| e.0 == names[k]) {
                        Some(e) => {
                            e.1 += ms;
                            e.2 += 1;
                        }
                        None => sum.push((names[k], ms, 1)),
                    }
                }
                let me: Vec<String> = (1..names.len())
                    .filter(|&k| names[k] == "me")
                    .map(|k| format!("{:.3}", v[k].wrapping_sub(v[k - 1]) as f64 * period))
                    .collect();
                if !me.is_empty() {
                    eprintln!("prof me por nível (grosso -> fino): {}", me.join(" "));
                }
                let total = v[names.len() - 1].wrapping_sub(v[0]) as f64 * period;
                let parts: Vec<String> = sum
                    .iter()
                    .map(|(n, ms, c)| {
                        format!(
                            "{n}{} {ms:.3}",
                            if *c > 1 {
                                format!("×{c}")
                            } else {
                                String::new()
                            }
                        )
                    })
                    .collect();
                eprintln!("prof {what}: total {total:.3} ms | {}", parts.join(" | "));
            });
        };
        prof_report("análise");
        if let Some(e) = it.cam_last() {
            let src = ["parada", "anterior", "global"][(e[19].max(0.0).round() as usize).min(2)];
            // R em graus (log), colunas e[0..3], e[4..7], e[8..11].
            let (r01, r02, r12) = (e[4], e[8], e[9]);
            let (r10, r20, r21) = (e[1], e[2], e[6]);
            let v = [r21 - r12, r02 - r20, r10 - r01].map(|x| (0.5 * x).asin().to_degrees());
            eprintln!(
                "câmera: válida {} concordância {:.0}% (inicial: {src}) rot≈({:.2},{:.2},{:.2})° T=({:.3},{:.3},{:.3})",
                e[15],
                e[16] * 100.0,
                v[0],
                v[1],
                v[2],
                e[12],
                e[13],
                e[14]
            );
        }
        let tm = Instant::now();
        const N: u32 = 20;
        gpu.submit(|cmd| {
            crate::common::prof::begin(&gpu.d.fns, cmd);
            for _ in 0..N {
                it.record_interp(&gpu.d.fns, cmd, t);
            }
        });
        prof_report("geração ×20");
        let tg = tm.elapsed() / N;
        eprintln!(
            "análise (com submit) {:.3} ms, gerado {:.3} ms",
            ta.as_secs_f64() * 1e3,
            tg.as_secs_f64() * 1e3
        );

        let own = gpu.d.own_queue.as_ref().unwrap();
        let (ext, swap_rb, variant) = it.describe();
        let mut imgs = vec![
            (it.previous(), "0-prev"),
            (it.output(), "1-gen"),
            (it.current(), "2-cur"),
        ];
        if let Some(ui) = it.ui() {
            imgs.push((ui, "3-ui"));
        }
        if let Some([ep, ec, _, _]) = it.early_images() {
            imgs.push((ep, "4-early-prev"));
            imgs.push((ec, "5-early-cur"));
        }
        if let Some([zp, zc]) = it.depth_images() {
            imgs.push((zp, "6-depth-prev"));
            imgs.push((zc, "7-depth-cur"));
        }
        let j = crate::dump::dump(
            &gpu.d,
            own.queue,
            &own.lock,
            0,
            &imgs,
            PathBuf::from(&out),
            ext,
            swap_rb,
            variant,
        )
        .unwrap();
        if let Some(j) = j {
            j.join().unwrap();
        }
        if std::env::var("ROSE_FSR_REPLAY_FLOW").is_ok_and(|v| v == "1" || v == "pred") {
            let (fi, fe) = it.flow_image();
            let j = crate::dump::dump(
                &gpu.d,
                own.queue,
                &own.lock,
                0,
                &[(fi, "flow")],
                PathBuf::from(&out),
                fe,
                false,
                0,
            )
            .unwrap();
            if let Some(j) = j {
                j.join().unwrap();
            }
        }
        // ROSE_FSR_REPLAY_STAT=1: máscaras de estático da câmera (R16F cru:
        // metade inicial do arquivo .rg16f).
        if std::env::var("ROSE_FSR_REPLAY_STAT").is_ok_and(|v| v == "1")
            && let Some([sp, sc]) = it.cam_stat_images()
        {
            let j = crate::dump::dump(
                &gpu.d,
                own.queue,
                &own.lock,
                0,
                &[(sp, "flow-statp"), (sc, "flow-statc")],
                PathBuf::from(&out),
                ext,
                false,
                0,
            )
            .unwrap();
            if let Some(j) = j {
                j.join().unwrap();
            }
        }
        eprintln!("gravado {out}-*.ppm");
        device.device_wait_idle().unwrap();
    }
}

/// Modo B na GPU: a "cena" do jogo (RGBA8, em SHADER_READ_ONLY) é copiada por
/// `capture::record_scene_copy` para uma imagem BGRA (como no present), entra
/// no histórico e é lida de volta: tem que sair idêntica.
#[test]
#[ignore]
fn scene_copy() {
    let (w, h) = (640u32, 360u32);
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            rgba.extend_from_slice(&[(x & 255) as u8, (y & 255) as u8, ((x ^ y) & 255) as u8, 255]);
        }
    }
    let out =
        std::env::var("ROSE_FSR_REPLAY_OUT").unwrap_or_else(|_| "/tmp/rose-fsr-scene-copy".into());
    unsafe {
        let (gpu, device) = setup();
        let scene = gpu.image(
            w,
            h,
            &rgba,
            vk::Format::R8G8B8A8_UNORM,
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
        );
        let blank = vec![0u8; (w * h * 4) as usize];
        let dst = gpu.proxy(w, h, &blank);
        let f = crate::capture::Found {
            scene,
            scene_layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            format: vk::Format::R8G8B8A8_UNORM,
            w,
            h,
            depth: None,
            depth_layout: vk::ImageLayout::UNDEFINED,
            early: None,
            depth_format: vk::Format::UNDEFINED,
            depth_samples: vk::SampleCountFlags::TYPE_1,
            depth_sampled: false,
        };
        gpu.submit(|cmd| {
            crate::capture::record_scene_copy(&gpu.d.fns, cmd, &f, dst, vk::Format::B8G8R8A8_UNORM)
        });
        // A cena tem que voltar ao layout original: copia de novo (validaria o layout).
        gpu.submit(|cmd| {
            crate::capture::record_scene_copy(&gpu.d.fns, cmd, &f, dst, vk::Format::B8G8R8A8_UNORM)
        });
        // Modo cedo: cópia injetada "depois do resolve" -> imagem própria -> dst.
        crate::capture::test_set_scene(scene, w, h, vk::Format::R8G8B8A8_UNORM);
        gpu.submit(|cmd| {
            crate::capture::early_copy(
                &gpu.d,
                cmd,
                scene,
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            )
        });
        let early = crate::capture::test_early().expect("imagem do modo cedo");
        let fe = crate::capture::Found {
            scene: early,
            scene_layout: vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            ..f
        };
        // Destino novo (zerado): o resultado só pode vir do caminho cedo.
        let dst = gpu.proxy(w, h, &blank);
        gpu.submit(|cmd| {
            crate::capture::record_scene_copy(&gpu.d.fns, cmd, &fe, dst, vk::Format::B8G8R8A8_UNORM)
        });
        let extent = vk::Extent2D {
            width: w,
            height: h,
        };
        let mut it = Interp::new(&gpu.d, vk::Format::B8G8R8A8_UNORM, extent, 0)
            .unwrap()
            .expect("interp");
        gpu.submit(|cmd| it.record_frame(&gpu.d.fns, cmd, dst, None, None, None));
        let own = gpu.d.own_queue.as_ref().unwrap();
        let (ext, swap_rb, variant) = it.describe();
        let imgs = [(it.current(), "cena")];
        let j = crate::dump::dump(
            &gpu.d,
            own.queue,
            &own.lock,
            0,
            &imgs,
            PathBuf::from(&out),
            ext,
            swap_rb,
            variant,
        )
        .unwrap();
        j.unwrap().join().unwrap();
        device.device_wait_idle().unwrap();
    }
    let (w2, h2, bgra) = read_ppm(&format!("{out}-cena.ppm"));
    assert_eq!((w2, h2), (w, h));
    let mut bad = 0;
    for (k, (a, b)) in bgra
        .as_chunks::<4>()
        .0
        .iter()
        .zip(rgba.as_chunks::<4>().0)
        .enumerate()
    {
        // read_ppm devolve BGRA.
        if [a[2], a[1], a[0]] != [b[0], b[1], b[2]] {
            if bad < 5 {
                eprintln!("pixel {k}: {:?} != {:?}", [a[2], a[1], a[0]], &b[..3]);
            }
            bad += 1;
        }
    }
    assert_eq!(bad, 0, "pixels diferentes");
    eprintln!("cópia da cena: {} pixels idênticos", w * h);
}

/// Profundidade: imagem D32 (MSAA 8x e 1x, como a do jogo) limpa com um valor
/// conhecido, copiada por `depth::Pipe` para R32F e lida de volta.
#[test]
#[ignore]
fn depth_copy() {
    let (w, h) = (320u32, 200u32);
    let out = std::env::var("ROSE_FSR_REPLAY_OUT").unwrap_or_else(|_| "/tmp/rose-fsr-depth".into());
    for (k, samples) in [vk::SampleCountFlags::TYPE_8, vk::SampleCountFlags::TYPE_1]
        .into_iter()
        .enumerate()
    {
        let value = 0.25 + 0.5 * k as f32;
        let prefix = format!("{out}-{k}");
        unsafe {
            let (gpu, device) = setup();
            let dev = &gpu.d.fns;
            let zimg = dev
                .create_image(
                    &vk::ImageCreateInfo::default()
                        .image_type(vk::ImageType::TYPE_2D)
                        .format(vk::Format::D32_SFLOAT)
                        .extent(vk::Extent3D {
                            width: w,
                            height: h,
                            depth: 1,
                        })
                        .mip_levels(1)
                        .array_layers(1)
                        .samples(samples)
                        .tiling(vk::ImageTiling::OPTIMAL)
                        .usage(
                            vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT
                                | vk::ImageUsageFlags::SAMPLED
                                | vk::ImageUsageFlags::TRANSFER_DST,
                        )
                        .initial_layout(vk::ImageLayout::UNDEFINED),
                    None,
                )
                .unwrap();
            let req = dev.get_image_memory_requirements(zimg);
            let mt = gpu
                .d
                .memory_type(req.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL)
                .unwrap();
            let mem = dev
                .allocate_memory(
                    &vk::MemoryAllocateInfo::default()
                        .allocation_size(req.size)
                        .memory_type_index(mt),
                    None,
                )
                .unwrap();
            dev.bind_image_memory(zimg, mem, 0).unwrap();
            let zr = vk::ImageSubresourceRange {
                aspect_mask: vk::ImageAspectFlags::DEPTH,
                base_mip_level: 0,
                level_count: 1,
                base_array_layer: 0,
                layer_count: 1,
            };
            let ad = vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL;
            gpu.submit(|cmd| {
                let b = |l0, l1| {
                    vk::ImageMemoryBarrier::default()
                        .src_access_mask(vk::AccessFlags::MEMORY_WRITE)
                        .dst_access_mask(
                            vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE,
                        )
                        .old_layout(l0)
                        .new_layout(l1)
                        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .image(zimg)
                        .subresource_range(zr)
                };
                let all = vk::PipelineStageFlags::ALL_COMMANDS;
                let td = vk::ImageLayout::TRANSFER_DST_OPTIMAL;
                dev.cmd_pipeline_barrier(
                    cmd,
                    all,
                    all,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &[b(vk::ImageLayout::UNDEFINED, td)],
                );
                dev.cmd_clear_depth_stencil_image(
                    cmd,
                    zimg,
                    td,
                    &vk::ClearDepthStencilValue {
                        depth: value,
                        stencil: 0,
                    },
                    &[zr],
                );
                dev.cmd_pipeline_barrier(
                    cmd,
                    all,
                    all,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &[b(td, ad)],
                );
            });
            let f = crate::capture::Found {
                scene: vk::Image::null(),
                scene_layout: vk::ImageLayout::UNDEFINED,
                format: vk::Format::UNDEFINED,
                w,
                h,
                depth: Some(zimg),
                depth_layout: ad,
                early: None,
                depth_format: vk::Format::D32_SFLOAT,
                depth_samples: samples,
                depth_sampled: true,
            };
            let ext = vk::Extent2D {
                width: w,
                height: h,
            };
            let mut zs = crate::depth::create_images(&gpu.d, ext, 1, &[0]).unwrap();
            let mut pipe = crate::depth::Pipe::new(&gpu.d, samples, 1).unwrap();
            let view = dev
                .create_image_view(
                    &vk::ImageViewCreateInfo::default()
                        .image(zimg)
                        .view_type(vk::ImageViewType::TYPE_2D)
                        .format(vk::Format::D32_SFLOAT)
                        .subresource_range(zr),
                    None,
                )
                .unwrap();
            gpu.submit(|cmd| pipe.record(&gpu.d, cmd, &f, view, &zs[0], 0));
            // Duas vezes: a imagem do jogo tem que ter voltado ao layout de antes.
            gpu.submit(|cmd| pipe.record(&gpu.d, cmd, &f, view, &zs[0], 0));
            let own = gpu.d.own_queue.as_ref().unwrap();
            let imgs = [(zs[0].image, "depth")];
            let j = crate::dump::dump(
                &gpu.d,
                own.queue,
                &own.lock,
                0,
                &imgs,
                PathBuf::from(&prefix),
                ext,
                false,
                0,
            )
            .unwrap();
            j.unwrap().join().unwrap();
            device.device_wait_idle().unwrap();
            pipe.destroy(&gpu.d);
            crate::depth::destroy_images(&gpu.d, &mut zs);
            dev.destroy_image_view(view, None);
            dev.destroy_image(zimg, None);
            dev.free_memory(mem, None);
        }
        let (w2, h2, px) = read_pfm(&format!("{prefix}-depth.pfm"));
        assert_eq!((w2, h2), (w, h));
        let bad = px
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|b| f32::from_le_bytes(**b) != value)
            .count();
        assert_eq!(bad, 0, "{samples:?}: pixels com profundidade errada");
        eprintln!("profundidade {samples:?}: {} pixels = {value}", w * h);
    }
}
