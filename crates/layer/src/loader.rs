//! Estruturas da interface loader <-> camada (vk_layer.h), que o ash não expõe.

use ash::vk;
use std::ffi::{c_char, c_void};

pub const LAYER_NEGOTIATE_INTERFACE_STRUCT: i32 = 1;

pub type PfnGetPhysicalDeviceProcAddr =
    unsafe extern "system" fn(vk::Instance, *const c_char) -> vk::PFN_vkVoidFunction;

#[repr(C)]
pub struct NegotiateLayerInterface {
    pub s_type: i32,
    pub p_next: *mut c_void,
    pub loader_layer_interface_version: u32,
    pub pfn_get_instance_proc_addr: Option<vk::PFN_vkGetInstanceProcAddr>,
    pub pfn_get_device_proc_addr: Option<vk::PFN_vkGetDeviceProcAddr>,
    pub pfn_get_physical_device_proc_addr: Option<PfnGetPhysicalDeviceProcAddr>,
}

/// VkLayerFunction
pub const VK_LAYER_LINK_INFO: i32 = 0;
pub const VK_LOADER_DATA_CALLBACK: i32 = 1;

#[repr(C)]
pub struct LayerInstanceLink {
    pub p_next: *mut LayerInstanceLink,
    pub pfn_next_get_instance_proc_addr: vk::PFN_vkGetInstanceProcAddr,
    pub pfn_next_get_physical_device_proc_addr: Option<PfnGetPhysicalDeviceProcAddr>,
}

/// VkLayerInstanceCreateInfo. A union `u` é lida só pelo primeiro ponteiro.
#[repr(C)]
pub struct LayerInstanceCreateInfo {
    pub s_type: vk::StructureType,
    pub p_next: *const c_void,
    pub function: i32,
    pub u: *mut c_void,
}

#[repr(C)]
pub struct LayerDeviceLink {
    pub p_next: *mut LayerDeviceLink,
    pub pfn_next_get_instance_proc_addr: vk::PFN_vkGetInstanceProcAddr,
    pub pfn_next_get_device_proc_addr: vk::PFN_vkGetDeviceProcAddr,
}

#[repr(C)]
pub struct LayerDeviceCreateInfo {
    pub s_type: vk::StructureType,
    pub p_next: *const c_void,
    pub function: i32,
    pub u: *mut c_void,
}

pub type PfnSetDeviceLoaderData = unsafe extern "system" fn(vk::Device, *mut c_void) -> vk::Result;

/// Procura na cadeia pNext uma struct do loader com o sType e a função pedidos.
unsafe fn find<T>(mut p: *const c_void, s_type: vk::StructureType, function: i32) -> *mut T {
    #[repr(C)]
    struct Header {
        s_type: vk::StructureType,
        p_next: *const c_void,
        function: i32,
    }
    while !p.is_null() {
        let h = &*(p as *const Header);
        if h.s_type == s_type && h.function == function {
            return p as *mut T;
        }
        p = h.p_next;
    }
    std::ptr::null_mut()
}

pub unsafe fn find_instance_info(
    ci: *const vk::InstanceCreateInfo,
    function: i32,
) -> *mut LayerInstanceCreateInfo {
    find(
        (*ci).p_next,
        vk::StructureType::LOADER_INSTANCE_CREATE_INFO,
        function,
    )
}

pub unsafe fn find_device_info(
    ci: *const vk::DeviceCreateInfo,
    function: i32,
) -> *mut LayerDeviceCreateInfo {
    find(
        (*ci).p_next,
        vk::StructureType::LOADER_DEVICE_CREATE_INFO,
        function,
    )
}
