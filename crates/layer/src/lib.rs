//! VK_LAYER_ROSE_fsr: camada Vulkan explícita.
//!
//! Fase atual: passthrough + proxy swapchain (o jogo renderiza em imagens
//! nossas; copiamos para o swapchain real no present). Isso desacopla o jogo
//! da apresentação, base para a geração de quadros.

#![allow(unsafe_op_in_unsafe_fn, clippy::missing_safety_doc)]

mod loader;
#[macro_use]
mod log;
mod cam;
mod capture;
mod common;
mod depth;
mod dump;
mod interp;
#[cfg(test)]
mod replay;
mod state;
mod swapchain;
mod threaded;
mod trace;

use ash::vk::{self, Handle};
use state::{DeviceData, InstanceData, key};
use std::collections::HashMap;
use std::ffi::{CStr, c_char, c_void};
use std::mem::transmute;
use std::sync::{Arc, Mutex};

// ---------------------------------------------------------------------------
// Negociação com o loader (único símbolo exportado)
// ---------------------------------------------------------------------------

#[unsafe(no_mangle)]
pub unsafe extern "system" fn vkNegotiateLoaderLayerInterfaceVersion(
    p: *mut loader::NegotiateLayerInterface,
) -> vk::Result {
    if p.is_null() || (*p).s_type != loader::LAYER_NEGOTIATE_INTERFACE_STRUCT {
        return vk::Result::ERROR_INITIALIZATION_FAILED;
    }
    if (*p).loader_layer_interface_version < 2 {
        return vk::Result::ERROR_INITIALIZATION_FAILED;
    }
    (*p).loader_layer_interface_version = 2;
    (*p).pfn_get_instance_proc_addr = Some(layer_get_instance_proc_addr);
    (*p).pfn_get_device_proc_addr = Some(layer_get_device_proc_addr);
    (*p).pfn_get_physical_device_proc_addr = None;
    log!(
        "rose-fsr layer {} carregada (pid {}, passthrough={})",
        env!("CARGO_PKG_VERSION"),
        std::process::id(),
        state::passthrough()
    );
    let c = state::config();
    log!(
        "config: sync={} mult={} fg={} debug={} proxies={} present_mode={:?} hudless={:?}",
        c.sync,
        c.mult,
        c.fg,
        c.debug,
        c.proxies,
        c.present_mode,
        capture::mode()
    );
    vk::Result::SUCCESS
}

// ---------------------------------------------------------------------------
// Tabelas de hooks
// ---------------------------------------------------------------------------

macro_rules! pfn {
    ($f:expr) => {
        Some(transmute::<*const (), unsafe extern "system" fn()>(
            $f as *const (),
        ))
    };
}

unsafe fn instance_hook(name: &CStr) -> vk::PFN_vkVoidFunction {
    match name.to_bytes() {
        b"vkGetInstanceProcAddr" => {
            pfn!(layer_get_instance_proc_addr as vk::PFN_vkGetInstanceProcAddr)
        }
        b"vkCreateInstance" => pfn!(create_instance as vk::PFN_vkCreateInstance),
        b"vkDestroyInstance" => pfn!(destroy_instance as vk::PFN_vkDestroyInstance),
        b"vkCreateDevice" => pfn!(create_device as vk::PFN_vkCreateDevice),
        _ => None,
    }
}

unsafe fn device_hook(name: &CStr) -> vk::PFN_vkVoidFunction {
    if let Some(f) = trace::hook(name) {
        return Some(f);
    }
    if let Some(f) = capture::hook(name) {
        return Some(f);
    }
    match name.to_bytes() {
        b"vkGetDeviceProcAddr" => pfn!(layer_get_device_proc_addr as vk::PFN_vkGetDeviceProcAddr),
        b"vkDestroyDevice" => pfn!(destroy_device as vk::PFN_vkDestroyDevice),
        b"vkGetDeviceQueue" => pfn!(get_device_queue as vk::PFN_vkGetDeviceQueue),
        b"vkGetDeviceQueue2" => pfn!(get_device_queue2 as vk::PFN_vkGetDeviceQueue2),
        b"vkCreateSwapchainKHR" => {
            pfn!(swapchain::create_swapchain as vk::PFN_vkCreateSwapchainKHR)
        }
        b"vkDestroySwapchainKHR" => {
            pfn!(swapchain::destroy_swapchain as vk::PFN_vkDestroySwapchainKHR)
        }
        b"vkGetSwapchainImagesKHR" => {
            pfn!(swapchain::get_swapchain_images as vk::PFN_vkGetSwapchainImagesKHR)
        }
        b"vkQueuePresentKHR" => pfn!(swapchain::queue_present as vk::PFN_vkQueuePresentKHR),
        b"vkAcquireNextImageKHR" => {
            pfn!(swapchain::acquire_next_image as vk::PFN_vkAcquireNextImageKHR)
        }
        b"vkAcquireNextImage2KHR" => {
            pfn!(swapchain::acquire_next_image2 as vk::PFN_vkAcquireNextImage2KHR)
        }
        b"vkDeviceWaitIdle" => pfn!(device_wait_idle as vk::PFN_vkDeviceWaitIdle),
        _ => None,
    }
}

unsafe extern "system" fn layer_get_instance_proc_addr(
    instance: vk::Instance,
    name: *const c_char,
) -> vk::PFN_vkVoidFunction {
    if name.is_null() {
        return None;
    }
    let n = CStr::from_ptr(name);
    if let Some(f) = instance_hook(n) {
        return Some(f);
    }
    if instance == vk::Instance::null() {
        return None;
    }
    if let Some(f) = device_hook(n) {
        return Some(f);
    }
    match state::instance(key(instance)) {
        Some(i) => (i.next_gipa)(instance, name),
        None => None,
    }
}

unsafe extern "system" fn layer_get_device_proc_addr(
    device: vk::Device,
    name: *const c_char,
) -> vk::PFN_vkVoidFunction {
    if name.is_null() || device == vk::Device::null() {
        return None;
    }
    let n = CStr::from_ptr(name);
    if let Some(f) = device_hook(n) {
        return Some(f);
    }
    match state::device(key(device)) {
        Some(d) => (d.next_gdpa)(device, name),
        None => None,
    }
}

fn as_ptr(f: vk::PFN_vkVoidFunction) -> *const c_void {
    f.map_or(std::ptr::null(), |f| f as *const c_void)
}

// ---------------------------------------------------------------------------
// Instância
// ---------------------------------------------------------------------------

unsafe extern "system" fn create_instance(
    ci: *const vk::InstanceCreateInfo,
    alloc: *const vk::AllocationCallbacks<'_>,
    out: *mut vk::Instance,
) -> vk::Result {
    let info = loader::find_instance_info(ci, loader::VK_LAYER_LINK_INFO);
    if info.is_null() || (*info).u.is_null() {
        return vk::Result::ERROR_INITIALIZATION_FAILED;
    }
    let link = (*info).u as *mut loader::LayerInstanceLink;
    let next_gipa = (*link).pfn_next_get_instance_proc_addr;
    // Avança a cadeia para a próxima camada.
    (*info).u = (*link).p_next as *mut c_void;

    let Some(next_create) = next_gipa(vk::Instance::null(), c"vkCreateInstance".as_ptr()) else {
        return vk::Result::ERROR_INITIALIZATION_FAILED;
    };
    let next_create: vk::PFN_vkCreateInstance = transmute(next_create);
    let r = next_create(ci, alloc, out);
    if r != vk::Result::SUCCESS {
        return r;
    }

    let inst = *out;
    let fns = ash::Instance::load(
        &ash::StaticFn {
            get_instance_proc_addr: next_gipa,
        },
        inst,
    );
    let surface = ash::khr::surface::InstanceFn::load(|n| as_ptr(next_gipa(inst, n.as_ptr())));

    let app = (*ci).p_application_info;
    let (app_name, engine, api) = if app.is_null() {
        (String::from("?"), String::from("?"), 0)
    } else {
        let s = |p: *const c_char| {
            if p.is_null() {
                String::from("?")
            } else {
                CStr::from_ptr(p).to_string_lossy().into_owned()
            }
        };
        (
            (s)((*app).p_application_name),
            (s)((*app).p_engine_name),
            (*app).api_version,
        )
    };
    log!(
        "vkCreateInstance: app={app_name} engine={engine} api={}.{}.{}",
        vk::api_version_major(api),
        vk::api_version_minor(api),
        vk::api_version_patch(api)
    );

    state::insert_instance(
        key(inst),
        Arc::new(InstanceData {
            handle: inst,
            next_gipa,
            fns,
            surface,
        }),
    );
    vk::Result::SUCCESS
}

unsafe extern "system" fn destroy_instance(
    instance: vk::Instance,
    alloc: *const vk::AllocationCallbacks<'_>,
) {
    if instance == vk::Instance::null() {
        return;
    }
    if let Some(i) = state::remove_instance(key(instance)) {
        (i.fns.fp_v1_0().destroy_instance)(instance, alloc);
        log!("vkDestroyInstance");
    }
}

// ---------------------------------------------------------------------------
// Device
// ---------------------------------------------------------------------------

unsafe extern "system" fn create_device(
    physical: vk::PhysicalDevice,
    ci: *const vk::DeviceCreateInfo,
    alloc: *const vk::AllocationCallbacks<'_>,
    out: *mut vk::Device,
) -> vk::Result {
    let Some(inst) = state::instance(key(physical)) else {
        log!("vkCreateDevice: instância desconhecida");
        return vk::Result::ERROR_INITIALIZATION_FAILED;
    };
    let info = loader::find_device_info(ci, loader::VK_LAYER_LINK_INFO);
    if info.is_null() || (*info).u.is_null() {
        return vk::Result::ERROR_INITIALIZATION_FAILED;
    }
    let link = (*info).u as *mut loader::LayerDeviceLink;
    let next_gipa = (*link).pfn_next_get_instance_proc_addr;
    let next_gdpa = (*link).pfn_next_get_device_proc_addr;
    (*info).u = (*link).p_next as *mut c_void;

    let Some(next_create) = next_gipa(inst.handle, c"vkCreateDevice".as_ptr()) else {
        return vk::Result::ERROR_INITIALIZATION_FAILED;
    };
    let next_create: vk::PFN_vkCreateDevice = transmute(next_create);
    trace::log_device_extensions(&*ci);

    let game_qcis: &[vk::DeviceQueueCreateInfo<'_>] = if (*ci).queue_create_info_count == 0 {
        &[]
    } else {
        std::slice::from_raw_parts(
            (*ci).p_queue_create_infos,
            (*ci).queue_create_info_count as usize,
        )
    };

    // Pede uma fila extra só nossa (de preferência compute assíncrona).
    let plan = if state::passthrough() || state::config().sync {
        None
    } else {
        plan_own_queue(&inst, physical, game_qcis)
    };

    let mut own_index: Option<(u32, u32)> = None;
    let mut r = vk::Result::ERROR_INITIALIZATION_FAILED;
    if let Some(plan) = &plan {
        let mut mci = *ci;
        mci.queue_create_info_count = plan.qcis.len() as u32;
        mci.p_queue_create_infos = plan.qcis.as_ptr();
        r = next_create(physical, &mci, alloc, out);
        if r == vk::Result::SUCCESS {
            own_index = Some((plan.family, plan.index));
        } else {
            log!("vkCreateDevice com fila extra falhou ({r:?}); tentando sem");
        }
    }
    if own_index.is_none() {
        r = next_create(physical, ci, alloc, out);
    }
    if r != vk::Result::SUCCESS {
        return r;
    }
    let dev = *out;

    let cb = loader::find_device_info(ci, loader::VK_LOADER_DATA_CALLBACK);
    let set_loader_data: Option<loader::PfnSetDeviceLoaderData> =
        if cb.is_null() || (*cb).u.is_null() {
            None
        } else {
            Some(transmute::<*mut c_void, loader::PfnSetDeviceLoaderData>(
                (*cb).u,
            ))
        };

    let fns = ash::Device::load_with(|n| as_ptr(next_gdpa(dev, n.as_ptr())), dev);
    let swap = ash::khr::swapchain::DeviceFn::load(|n| as_ptr(next_gdpa(dev, n.as_ptr())));
    let mem_props = inst.fns.get_physical_device_memory_properties(physical);
    let props = inst.fns.get_physical_device_properties(physical);
    let gpu = CStr::from_ptr(props.device_name.as_ptr()).to_string_lossy();

    let mut queue_families = HashMap::new();
    // Registra as filas do jogo, caso ele as obtenha por caminhos que não interceptamos.
    for q in game_qcis.iter().filter(|q| q.flags.is_empty()) {
        for idx in 0..q.queue_count {
            let queue = fns.get_device_queue(q.queue_family_index, idx);
            queue_families.insert(queue.as_raw(), q.queue_family_index);
        }
    }
    let mut game_families: Vec<u32> = game_qcis.iter().map(|q| q.queue_family_index).collect();
    game_families.sort_unstable();
    game_families.dedup();

    let own_queue = own_index.and_then(|(family, index)| {
        let queue = fns.get_device_queue(family, index);
        // Fila criada por nós: o loader precisa preencher a dispatch table.
        if let Some(set) = set_loader_data {
            let r = set(dev, queue.as_raw() as usize as *mut c_void);
            if r != vk::Result::SUCCESS {
                log!("vkSetDeviceLoaderData(fila) falhou: {r:?}");
                return None;
            }
        }
        Some(state::OwnQueue {
            queue,
            family,
            lock: Mutex::new(()),
        })
    });

    log!(
        "vkCreateDevice: {gpu}, filas do jogo {:?}, fila própria {:?}",
        game_qcis
            .iter()
            .map(|q| (q.queue_family_index, q.queue_count))
            .collect::<Vec<_>>(),
        own_index
    );

    state::insert_device(
        key(dev),
        Arc::new(DeviceData {
            handle: dev,
            physical,
            instance: inst,
            next_gdpa,
            fns,
            swap,
            set_loader_data,
            mem_props,
            queue_families: Mutex::new(queue_families),
            swapchains: Mutex::new(HashMap::new()),
            own_queue,
            game_families,
        }),
    );
    vk::Result::SUCCESS
}

/// Lista de VkDeviceQueueCreateInfo com uma fila a mais para a camada.
struct QueuePlan {
    qcis: Vec<vk::DeviceQueueCreateInfo<'static>>,
    _priorities: Vec<Box<[f32]>>,
    family: u32,
    index: u32,
}

unsafe fn plan_own_queue(
    inst: &InstanceData,
    physical: vk::PhysicalDevice,
    game: &[vk::DeviceQueueCreateInfo<'_>],
) -> Option<QueuePlan> {
    let families = inst
        .fns
        .get_physical_device_queue_family_properties(physical);
    let used = |f: u32| -> u32 {
        game.iter()
            .filter(|q| q.queue_family_index == f && q.flags.is_empty())
            .map(|q| q.queue_count)
            .sum()
    };
    let has = |f: &vk::QueueFamilyProperties, b: vk::QueueFlags| f.queue_flags.contains(b);
    // 1º: compute sem graphics (fila assíncrona); 2º: graphics.
    let pick = |want_graphics: bool| {
        families.iter().enumerate().find_map(|(i, f)| {
            let i = i as u32;
            let ok = has(f, vk::QueueFlags::COMPUTE)
                && has(f, vk::QueueFlags::GRAPHICS) == want_graphics
                && used(i) < f.queue_count;
            ok.then_some(i)
        })
    };
    let family = pick(false).or_else(|| pick(true))?;
    let index = used(family);

    let mut priorities: Vec<Box<[f32]>> = Vec::new();
    let mut qcis: Vec<vk::DeviceQueueCreateInfo<'static>> = Vec::new();
    let mut merged = false;
    for q in game {
        let mut q2: vk::DeviceQueueCreateInfo<'static> = std::mem::transmute(*q);
        if !merged && q.queue_family_index == family && q.flags.is_empty() {
            let mut p: Vec<f32> =
                std::slice::from_raw_parts(q.p_queue_priorities, q.queue_count as usize).to_vec();
            p.push(1.0);
            let p = p.into_boxed_slice();
            q2.queue_count = p.len() as u32;
            q2.p_queue_priorities = p.as_ptr();
            priorities.push(p);
            merged = true;
        }
        qcis.push(q2);
    }
    if !merged {
        let p: Box<[f32]> = Box::new([1.0]);
        let q = vk::DeviceQueueCreateInfo {
            queue_family_index: family,
            queue_count: 1,
            p_queue_priorities: p.as_ptr(),
            ..Default::default()
        };
        priorities.push(p);
        qcis.push(q);
    }
    Some(QueuePlan {
        qcis,
        _priorities: priorities,
        family,
        index,
    })
}

unsafe extern "system" fn destroy_device(
    device: vk::Device,
    alloc: *const vk::AllocationCallbacks<'_>,
) {
    if device == vk::Device::null() {
        return;
    }
    if let Some(d) = state::remove_device(key(device)) {
        swapchain::destroy_all(&d);
        (d.fns.fp_v1_0().destroy_device)(device, alloc);
        log!("vkDestroyDevice");
    }
}

/// vkDeviceWaitIdle exige sincronização externa de todas as filas, inclusive a nossa.
unsafe extern "system" fn device_wait_idle(device: vk::Device) -> vk::Result {
    let Some(d) = state::device(key(device)) else {
        return vk::Result::ERROR_DEVICE_LOST;
    };
    match d.wait_idle() {
        Ok(()) => vk::Result::SUCCESS,
        Err(e) => e,
    }
}

unsafe extern "system" fn get_device_queue(
    device: vk::Device,
    family: u32,
    index: u32,
    out: *mut vk::Queue,
) {
    let Some(d) = state::device(key(device)) else {
        return;
    };
    (d.fns.fp_v1_0().get_device_queue)(device, family, index, out);
    if let Ok(mut m) = d.queue_families.lock() {
        m.insert((*out).as_raw(), family);
    }
}

unsafe extern "system" fn get_device_queue2(
    device: vk::Device,
    info: *const vk::DeviceQueueInfo2<'_>,
    out: *mut vk::Queue,
) {
    let Some(d) = state::device(key(device)) else {
        return;
    };
    (d.fns.fp_v1_1().get_device_queue2)(device, info, out);
    if !(*out).is_null()
        && let Ok(mut m) = d.queue_families.lock()
    {
        m.insert((*out).as_raw(), (*info).queue_family_index);
    }
}
