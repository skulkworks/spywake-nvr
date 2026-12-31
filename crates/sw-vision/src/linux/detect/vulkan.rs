//! Which graphics card Vulkan offers, by name. Asked only in the trial's own process: a driver runs as soon as it is asked.

use libloading::Library;
use std::ffi::{CStr, c_char, c_void};
use std::ptr;

/// `VkInstanceCreateInfo`.
#[repr(C)]
struct InstanceInfo {
    kind: i32,
    next: *const c_void,
    flags: u32,
    application: *const c_void,
    layers: u32,
    layer_names: *const *const c_char,
    extensions: u32,
    extension_names: *const *const c_char,
}

/// The start of `VkPhysicalDeviceProperties` (824 bytes in all), with more than enough room for the rest.
#[repr(C)]
struct Properties {
    api: u32,
    driver: u32,
    vendor: u32,
    device: u32,
    kind: i32,
    name: [u8; 256],
    rest: [u64; 128],
}

type Instance = *mut c_void;
type Device = *mut c_void;
type CreateInstance =
    unsafe extern "C" fn(*const InstanceInfo, *const c_void, *mut Instance) -> i32;
type DestroyInstance = unsafe extern "C" fn(Instance, *const c_void);
type EnumerateDevices = unsafe extern "C" fn(Instance, *mut u32, *mut Device) -> i32;
type GetProperties = unsafe extern "C" fn(Device, *mut Properties);

/// `VkPhysicalDeviceType`, best first: a card of its own, one inside the processor, a virtual machine's, anything else.
const HARDWARE: [i32; 4] = [2, 1, 3, 0];

/// The name of the card the WebGPU provider picks: the first of the best kind, as it asks for high performance. `Err`, in
/// plain words, when there is none.
pub(super) fn card() -> Result<String, String> {
    let found = devices()?;
    HARDWARE
        .iter()
        .find_map(|kind| found.iter().find(|(k, _)| k == kind))
        .map(|(_, name)| plain(name))
        .ok_or_else(|| {
            if found.is_empty() {
                "there is no graphics card with a Vulkan driver, or the server may not use it"
            } else {
                "the only Vulkan driver here is a software one, which is slower than using the processor directly"
            }
            .to_string()
        })
}

/// A card's name without what the driver adds in brackets: `AMD Radeon RX 6500 XT`.
fn plain(name: &str) -> String {
    name.split(" (").next().unwrap_or(name).trim().to_string()
}

/// Every device Vulkan lists, by its kind and name.
fn devices() -> Result<Vec<(i32, String)>, String> {
    let missing =
        |_| "no Vulkan is installed (libvulkan.so.1), which graphics cards need".to_string();
    // SAFETY: opening the system's Vulkan loader runs only its own start-up code. The four symbols are part of Vulkan 1.0,
    // which every loader exports with these signatures; the structures are laid out as Vulkan's C header has them, and
    // `Properties` is larger than what the driver writes (824 bytes). Every pointer handed over is to a live local, the count
    // passed to the second enumeration is the length of the buffer, and the instance is destroyed once, after its last use.
    unsafe {
        let vulkan = Library::new("libvulkan.so.1").map_err(missing)?;
        let create = vulkan
            .get::<CreateInstance>(b"vkCreateInstance\0")
            .map_err(missing)?;
        let destroy = vulkan
            .get::<DestroyInstance>(b"vkDestroyInstance\0")
            .map_err(missing)?;
        let list = vulkan
            .get::<EnumerateDevices>(b"vkEnumeratePhysicalDevices\0")
            .map_err(missing)?;
        let describe = vulkan
            .get::<GetProperties>(b"vkGetPhysicalDeviceProperties\0")
            .map_err(missing)?;
        let info = InstanceInfo {
            kind: 1,
            next: ptr::null(),
            flags: 0,
            application: ptr::null(),
            layers: 0,
            layer_names: ptr::null(),
            extensions: 0,
            extension_names: ptr::null(),
        };
        let mut instance = ptr::null_mut();
        // An error here is a loader without any driver.
        if create(&info, ptr::null(), &mut instance) != 0 || instance.is_null() {
            return Ok(vec![]);
        }
        // A driver that can't list its devices has none. 5: there were more than it said a moment ago.
        let mut count = 0;
        let mut found = vec![];
        if list(instance, &mut count, ptr::null_mut()) == 0 && count > 0 {
            found = vec![ptr::null_mut(); count as usize];
            if !matches!(list(instance, &mut count, found.as_mut_ptr()), 0 | 5) {
                count = 0;
            }
            found.truncate(count as usize);
        }
        let described = found
            .into_iter()
            .filter(|device| !device.is_null())
            .map(|device| {
                let mut p: Properties = std::mem::zeroed();
                describe(device, &mut p);
                let name = CStr::from_bytes_until_nul(&p.name).unwrap_or_default();
                (p.kind, name.to_string_lossy().into_owned())
            })
            .collect();
        destroy(instance, ptr::null());
        Ok(described)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_card_is_named_without_its_driver() {
        assert_eq!(
            plain("AMD Radeon RX 6500 XT (RADV NAVI24)"),
            "AMD Radeon RX 6500 XT"
        );
        assert_eq!(
            plain("Intel(R) UHD Graphics 630 (CFL GT2)"),
            "Intel(R) UHD Graphics 630"
        );
    }
}
