//! Estado global da camada, indexado pela "dispatch key" dos handles dispatcháveis.

use crate::loader::PfnSetDeviceLoaderData;
use crate::swapchain::Entry;
use ash::vk::{self, Handle};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};

pub struct InstanceData {
    pub handle: vk::Instance,
    pub next_gipa: vk::PFN_vkGetInstanceProcAddr,
    pub fns: ash::Instance,
    pub surface: ash::khr::surface::InstanceFn,
}

/// Fila exclusiva da camada (usada pela thread de apresentação).
pub struct OwnQueue {
    pub queue: vk::Queue,
    pub family: u32,
    /// Sincronização externa da fila (thread de present, acquire, vkDeviceWaitIdle).
    pub lock: Mutex<()>,
}

pub struct DeviceData {
    pub handle: vk::Device,
    pub physical: vk::PhysicalDevice,
    pub instance: Arc<InstanceData>,
    pub next_gdpa: vk::PFN_vkGetDeviceProcAddr,
    pub fns: ash::Device,
    pub swap: ash::khr::swapchain::DeviceFn,
    pub set_loader_data: Option<PfnSetDeviceLoaderData>,
    pub mem_props: vk::PhysicalDeviceMemoryProperties,
    /// VkQueue (raw) -> família.
    pub queue_families: Mutex<HashMap<u64, u32>>,
    /// VkSwapchainKHR (raw) -> estado do proxy.
    pub swapchains: Mutex<HashMap<u64, Entry>>,
    pub own_queue: Option<OwnQueue>,
    /// Famílias de fila que o próprio jogo criou.
    pub game_families: Vec<u32>,
}

impl DeviceData {
    pub fn queue_family(&self, queue: vk::Queue) -> u32 {
        self.queue_families
            .lock()
            .ok()
            .and_then(|m| m.get(&queue.as_raw()).copied())
            .unwrap_or(0)
    }

    /// vkDeviceWaitIdle exige acesso exclusivo a todas as filas: segura a
    /// nossa (a thread de apresentação pode estar submetendo nela).
    pub unsafe fn wait_idle(&self) -> Result<(), vk::Result> {
        let _g = self
            .own_queue
            .as_ref()
            .map(|q| q.lock.lock().unwrap_or_else(|e| e.into_inner()));
        self.fns.device_wait_idle()
    }

    pub fn memory_type(&self, bits: u32, wanted: vk::MemoryPropertyFlags) -> Option<u32> {
        let props = &self.mem_props;
        let find = |flags: vk::MemoryPropertyFlags| {
            (0..props.memory_type_count).find(|&i| {
                bits & (1 << i) != 0
                    && props.memory_types[i as usize]
                        .property_flags
                        .contains(flags)
            })
        };
        find(wanted).or_else(|| find(vk::MemoryPropertyFlags::empty()))
    }
}

static INSTANCES: RwLock<Option<HashMap<usize, Arc<InstanceData>>>> = RwLock::new(None);
static DEVICES: RwLock<Option<HashMap<usize, Arc<DeviceData>>>> = RwLock::new(None);

/// O loader grava o ponteiro da dispatch table no início de todo handle dispatchável.
pub unsafe fn key<H: Handle>(h: H) -> usize {
    *(h.as_raw() as usize as *const usize)
}

pub fn insert_instance(k: usize, d: Arc<InstanceData>) {
    if let Ok(mut g) = INSTANCES.write() {
        g.get_or_insert_with(HashMap::new).insert(k, d);
    }
}

pub fn remove_instance(k: usize) -> Option<Arc<InstanceData>> {
    INSTANCES.write().ok()?.as_mut()?.remove(&k)
}

pub fn instance(k: usize) -> Option<Arc<InstanceData>> {
    INSTANCES.read().ok()?.as_ref()?.get(&k).cloned()
}

pub fn insert_device(k: usize, d: Arc<DeviceData>) {
    if let Ok(mut g) = DEVICES.write() {
        g.get_or_insert_with(HashMap::new).insert(k, d);
    }
}

pub fn remove_device(k: usize) -> Option<Arc<DeviceData>> {
    DEVICES.write().ok()?.as_mut()?.remove(&k)
}

pub fn device(k: usize) -> Option<Arc<DeviceData>> {
    DEVICES.read().ok()?.as_ref()?.get(&k).cloned()
}

/// Configuração lida das variáveis de ambiente.
pub struct Config {
    /// Força o modo síncrono da fase 2 (cópia na fila do jogo).
    pub sync: bool,
    /// Quantas vezes cada quadro do jogo é apresentado (1 = normal).
    pub mult: u32,
    /// Quantidade de imagens proxy (0 = mesma do swapchain real).
    pub proxies: u32,
    pub present_mode: Option<vk::PresentModeKHR>,
    /// Interpolar os quadros extras (senão, duplica).
    pub fg: bool,
    /// 0 = normal, 1 = máscaras (azul: parado, vermelho: fallback), 2 = fluxo.
    pub debug: u32,
}

pub fn config() -> &'static Config {
    static C: std::sync::OnceLock<Config> = std::sync::OnceLock::new();
    C.get_or_init(|| {
        let var = |n: &str| std::env::var(n).ok();
        let num = |n: &str, def: u32, lo: u32, hi: u32| {
            var(n)
                .and_then(|v| v.trim().parse::<u32>().ok())
                .map_or(def, |v| v.clamp(lo, hi))
        };
        let present_mode = var("ROSE_FSR_PRESENT_MODE").and_then(|v| {
            match v.trim().to_ascii_lowercase().as_str() {
                "fifo" | "vsync" => Some(vk::PresentModeKHR::FIFO),
                "mailbox" => Some(vk::PresentModeKHR::MAILBOX),
                "immediate" => Some(vk::PresentModeKHR::IMMEDIATE),
                "fifo_relaxed" | "relaxed" => Some(vk::PresentModeKHR::FIFO_RELAXED),
                _ => None,
            }
        });
        Config {
            sync: var("ROSE_FSR_SYNC").is_some_and(|v| v == "1"),
            mult: num("ROSE_FSR_MULT", 1, 1, 4),
            proxies: num("ROSE_FSR_PROXIES", 0, 0, 8),
            present_mode,
            fg: var("ROSE_FSR_FG").is_none_or(|v| v != "0"),
            debug: num("ROSE_FSR_DEBUG", 0, 0, 3),
        }
    })
}

pub fn passthrough() -> bool {
    static P: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *P.get_or_init(|| std::env::var("ROSE_FSR_PASSTHROUGH").is_ok_and(|v| v == "1"))
}
