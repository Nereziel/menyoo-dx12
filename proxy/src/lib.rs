//! Universal DirectX 12 `dxgi.dll` drop-in proxy for `menyoo-dx12`.
//!
//! Drop `dxgi.dll` + `menyooStuff/` next to any DirectX 12 Windows `.exe`:
//! - Transparently forwards all 19 `System32\dxgi.dll` exports with zero ABI loss.
//! - Intercepts DX12 swapchain creation via COM vtable hooking (`CreateSwapChain`,
//!   `CreateSwapChainForHwnd`, `CreateSwapChainForCoreWindow`, and
//!   `CreateSwapChainForComposition`) to capture the live `ID3D12CommandQueue` & `ID3D12Device`.
//! - Leaves D3D11/D3D10/non-direct callers 100% untouched.
//! - Composites Vision Hax Post-FX and the Menyoo DX12 overlay directly inside `Present` /
//!   `Present1` across SDR, sRGB, typeless, HDR10 (`R10G10B10A2`), and scRGB (`FP16`) swapchains
//!   with ~0.00 ms GPU overhead whenever the menu & HUD are hidden.
//! - Handles `ResizeBuffers` & `ResizeBuffers1`, skips `DXGI_PRESENT_TEST`, enforces the
//!   universal Frame Rate Cap, reports real VRAM/RAM telemetry, subclasses `HWND` for wheel +
//!   open-menu key blocking, and enables Live Memory Scanning + optional `rvas.json` hooks.

#![cfg(all(windows, target_arch = "x86_64"))]

use std::cell::Cell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, Once, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_FENCE_FLAG_NONE, D3D12_RESOURCE_BARRIER,
    D3D12_RESOURCE_BARRIER_0, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
    D3D12_RESOURCE_BARRIER_FLAG_NONE, D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
    D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATES,
    D3D12_RESOURCE_TRANSITION_BARRIER, ID3D12CommandAllocator, ID3D12CommandList,
    ID3D12CommandQueue, ID3D12Device, ID3D12Fence, ID3D12GraphicsCommandList, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::Win32::Graphics::Dxgi::{
    DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_PRESENT_PARAMETERS, DXGI_QUERY_VIDEO_MEMORY_INFO,
    DXGI_SWAP_CHAIN_DESC, DXGI_SWAP_CHAIN_DESC1, IDXGIAdapter3, IDXGIFactory2, IDXGIFactory4,
    IDXGISwapChain1, IDXGISwapChain3,
};
use windows::core::{GUID, HRESULT, IUnknown, Interface};
use windows_sys::Win32::Foundation::{CloseHandle, HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::{
    DisableThreadLibraryCalls, GetModuleFileNameW, GetModuleHandleW, GetProcAddress, LoadLibraryW,
};
use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};
use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows_sys::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, INFINITE, WaitForSingleObject,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, GWLP_WNDPROC, SetWindowLongPtrW, WM_CHAR, WM_KEYDOWN, WM_KEYUP,
    WM_MOUSEWHEEL, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

const NUM_ALLOCS: usize = 4;

static DLL_HMODULE: AtomicUsize = AtomicUsize::new(0);
static DLL_DIR: OnceLock<PathBuf> = OnceLock::new();
static REAL_DXGI: AtomicUsize = AtomicUsize::new(0);
static INIT_EXPORTS_ONCE: Once = Once::new();
static PROXY_BOOTED: Once = Once::new();
static BASE_SCAN_STARTED: AtomicBool = AtomicBool::new(false);

// Cached real System32\dxgi.dll export addresses for our 3 hooked + 16 pass-through entry points.
static FN_CREATE_FACTORY: AtomicUsize = AtomicUsize::new(0);
static FN_CREATE_FACTORY1: AtomicUsize = AtomicUsize::new(0);
static FN_CREATE_FACTORY2: AtomicUsize = AtomicUsize::new(0);

static mut PASSTHRU_APPLY_COMPAT: usize = 0;
static mut PASSTHRU_COMPAT_STRING: usize = 0;
static mut PASSTHRU_COMPAT_VALUE: usize = 0;
static mut PASSTHRU_D3D10_CREATE_DEV: usize = 0;
static mut PASSTHRU_D3D10_CREATE_LAYERED: usize = 0;
static mut PASSTHRU_D3D10_GET_LAYERED_SZ: usize = 0;
static mut PASSTHRU_D3D10_REG_LAYERS: usize = 0;
static mut PASSTHRU_DECLARE_REMOVAL: usize = 0;
static mut PASSTHRU_DUMP_JOURNAL: usize = 0;
static mut PASSTHRU_GET_DEBUG_IF1: usize = 0;
static mut PASSTHRU_REPORT_ADAPTER: usize = 0;
static mut PASSTHRU_PIX_BEGIN: usize = 0;
static mut PASSTHRU_PIX_END: usize = 0;
static mut PASSTHRU_PIX_STATE: usize = 0;
static mut PASSTHRU_SET_APPCOMPAT: usize = 0;
static mut PASSTHRU_UPDATE_HMD: usize = 0;

static CHAINED_BACKEND: OnceLock<String> = OnceLock::new();

extern "system" fn init_real_dxgi_exports() {
    INIT_EXPORTS_ONCE.call_once(|| {
        // Resolve the folder containing this proxy DLL (safe outside DllMain).
        let hmod = DLL_HMODULE.load(Ordering::Relaxed);
        if hmod != 0 {
            let mut buf = [0u16; 1024];
            let len = unsafe {
                GetModuleFileNameW(hmod as *mut c_void, buf.as_mut_ptr(), buf.len() as u32) as usize
            };
            if len > 0 && len < buf.len() {
                let path = PathBuf::from(String::from_utf16_lossy(&buf[..len]));
                if let Some(parent) = path.parent() {
                    let _ = DLL_DIR.set(parent.to_path_buf());
                }
            }
        }

        // Load genuine `%SystemRoot%\System32\dxgi.dll` as our guaranteed fallback for all 19 exports.
        let mut sys = [0u16; 512];
        let n = unsafe { GetSystemDirectoryW(sys.as_mut_ptr(), sys.len() as u32) as usize };
        if n == 0 || n >= sys.len() - 12 {
            return;
        }
        let mut sys_wide: Vec<u16> = sys[..n].to_vec();
        for ch in "\\dxgi.dll\0".encode_utf16() {
            sys_wide.push(ch);
        }
        let sys_h = unsafe { LoadLibraryW(sys_wide.as_ptr()) };
        if sys_h.is_null() {
            return;
        }

        // Optional ReShade / OptiScaler / Special K chain-loading: if `dxgi_chain.dll` or
        // `dxgi.dll.bak` exists next to our proxy DLL, chain into it first while falling back to
        // `System32\dxgi.dll` for any internal exports the chained DLL does not provide!
        let mut primary_h = sys_h;
        if let Some(dir) = DLL_DIR.get() {
            for cand_name in ["dxgi_chain.dll", "dxgi.dll.bak"] {
                let cand = dir.join(cand_name);
                if cand.is_file() {
                    let wide: Vec<u16> = cand
                        .as_os_str()
                        .to_string_lossy()
                        .encode_utf16()
                        .chain(std::iter::once(0))
                        .collect();
                    let ch = unsafe { LoadLibraryW(wide.as_ptr()) };
                    if !ch.is_null()
                        && (ch as usize) != hmod
                        && unsafe { GetProcAddress(ch, b"CreateDXGIFactory1\0".as_ptr()).is_some() }
                    {
                        primary_h = ch;
                        let _ = CHAINED_BACKEND.set(cand_name.to_owned());
                        break;
                    }
                }
            }
        }
        REAL_DXGI.store(primary_h as usize, Ordering::Release);

        let resolve = |name: &[u8]| -> usize {
            unsafe {
                GetProcAddress(primary_h, name.as_ptr())
                    .or_else(|| GetProcAddress(sys_h, name.as_ptr()))
                    .map_or(0, |f| f as usize)
            }
        };
        FN_CREATE_FACTORY.store(resolve(b"CreateDXGIFactory\0"), Ordering::Release);
        FN_CREATE_FACTORY1.store(resolve(b"CreateDXGIFactory1\0"), Ordering::Release);
        FN_CREATE_FACTORY2.store(resolve(b"CreateDXGIFactory2\0"), Ordering::Release);

        unsafe {
            PASSTHRU_APPLY_COMPAT = resolve(b"ApplyCompatResolutionQuirking\0");
            PASSTHRU_COMPAT_STRING = resolve(b"CompatString\0");
            PASSTHRU_COMPAT_VALUE = resolve(b"CompatValue\0");
            PASSTHRU_D3D10_CREATE_DEV = resolve(b"DXGID3D10CreateDevice\0");
            PASSTHRU_D3D10_CREATE_LAYERED = resolve(b"DXGID3D10CreateLayeredDevice\0");
            PASSTHRU_D3D10_GET_LAYERED_SZ = resolve(b"DXGID3D10GetLayeredDeviceSize\0");
            PASSTHRU_D3D10_REG_LAYERS = resolve(b"DXGID3D10RegisterLayers\0");
            PASSTHRU_DECLARE_REMOVAL = resolve(b"DXGIDeclareAdapterRemovalSupport\0");
            PASSTHRU_DUMP_JOURNAL = resolve(b"DXGIDumpJournal\0");
            PASSTHRU_GET_DEBUG_IF1 = resolve(b"DXGIGetDebugInterface1\0");
            PASSTHRU_REPORT_ADAPTER = resolve(b"DXGIReportAdapterConfiguration\0");
            PASSTHRU_PIX_BEGIN = resolve(b"PIXBeginCapture\0");
            PASSTHRU_PIX_END = resolve(b"PIXEndCapture\0");
            PASSTHRU_PIX_STATE = resolve(b"PIXGetCaptureState\0");
            PASSTHRU_SET_APPCOMPAT = resolve(b"SetAppCompatStringPointer\0");
            PASSTHRU_UPDATE_HMD = resolve(b"UpdateHMDEmulationStatus\0");
        }
    });
}

/// Generates a zero-ABI-overhead x64 tail-jump trampoline for pass-through DXGI exports.
/// Preserves all integer & XMM argument registers and stack slots cleanly, even if invoked
/// before `CreateDXGIFactory*` initializes the dispatch table.
macro_rules! dxgi_passthru {
    ($export:ident, $slot:ident) => {
        #[unsafe(no_mangle)]
        #[unsafe(naked)]
        pub unsafe extern "system" fn $export() {
            core::arch::naked_asm!(
                "mov rax, qword ptr [rip + {slot}]",
                "test rax, rax",
                "jnz 2f",
                // Save Win64 volatile argument registers & 16-byte align stack for lazy init.
                "sub rsp, 0x68",
                "mov qword ptr [rsp + 0x20], rcx",
                "mov qword ptr [rsp + 0x28], rdx",
                "mov qword ptr [rsp + 0x30], r8",
                "mov qword ptr [rsp + 0x38], r9",
                "movdqu xmmword ptr [rsp + 0x40], xmm0",
                "movdqu xmmword ptr [rsp + 0x50], xmm1",
                "call {init}",
                "mov rcx, qword ptr [rsp + 0x20]",
                "mov rdx, qword ptr [rsp + 0x28]",
                "mov r8,  qword ptr [rsp + 0x30]",
                "mov r9,  qword ptr [rsp + 0x38]",
                "movdqu xmm0, xmmword ptr [rsp + 0x40]",
                "movdqu xmm1, xmmword ptr [rsp + 0x50]",
                "add rsp, 0x68",
                "mov rax, qword ptr [rip + {slot}]",
                "test rax, rax",
                "jz 3f",
                "2:",
                "jmp rax",
                "3:",
                "mov eax, 0x80004001", // E_NOTIMPL fallback
                "ret",
                slot = sym $slot,
                init = sym init_real_dxgi_exports,
            );
        }
    };
}

dxgi_passthru!(ApplyCompatResolutionQuirking, PASSTHRU_APPLY_COMPAT);
dxgi_passthru!(CompatString, PASSTHRU_COMPAT_STRING);
dxgi_passthru!(CompatValue, PASSTHRU_COMPAT_VALUE);
dxgi_passthru!(DXGID3D10CreateDevice, PASSTHRU_D3D10_CREATE_DEV);
dxgi_passthru!(DXGID3D10CreateLayeredDevice, PASSTHRU_D3D10_CREATE_LAYERED);
dxgi_passthru!(DXGID3D10GetLayeredDeviceSize, PASSTHRU_D3D10_GET_LAYERED_SZ);
dxgi_passthru!(DXGID3D10RegisterLayers, PASSTHRU_D3D10_REG_LAYERS);
dxgi_passthru!(DXGIDeclareAdapterRemovalSupport, PASSTHRU_DECLARE_REMOVAL);
dxgi_passthru!(DXGIDumpJournal, PASSTHRU_DUMP_JOURNAL);
dxgi_passthru!(DXGIGetDebugInterface1, PASSTHRU_GET_DEBUG_IF1);
dxgi_passthru!(DXGIReportAdapterConfiguration, PASSTHRU_REPORT_ADAPTER);
dxgi_passthru!(PIXBeginCapture, PASSTHRU_PIX_BEGIN);
dxgi_passthru!(PIXEndCapture, PASSTHRU_PIX_END);
dxgi_passthru!(PIXGetCaptureState, PASSTHRU_PIX_STATE);
dxgi_passthru!(SetAppCompatStringPointer, PASSTHRU_SET_APPCOMPAT);
dxgi_passthru!(UpdateHMDEmulationStatus, PASSTHRU_UPDATE_HMD);

// ---------------------------------------------------------------------------
// DllMain (strictly loader-lock safe)
// ---------------------------------------------------------------------------

#[unsafe(no_mangle)]
pub extern "system" fn DllMain(hinst: *mut c_void, reason: u32, _reserved: *mut c_void) -> i32 {
    if reason == 1 {
        // DLL_PROCESS_ATTACH
        DLL_HMODULE.store(hinst as usize, Ordering::Relaxed);
        unsafe {
            let _ = DisableThreadLibraryCalls(hinst);
        }
    }
    1
}

// ---------------------------------------------------------------------------
// Hooked DXGI Factory Creators
// ---------------------------------------------------------------------------

type CreateDxgiFactoryFn = unsafe extern "system" fn(*const GUID, *mut *mut c_void) -> HRESULT;
type CreateDxgiFactory2Fn =
    unsafe extern "system" fn(u32, *const GUID, *mut *mut c_void) -> HRESULT;

#[unsafe(no_mangle)]
pub unsafe extern "system" fn CreateDXGIFactory(
    riid: *const GUID,
    pp_factory: *mut *mut c_void,
) -> HRESULT {
    init_real_dxgi_exports();
    let ptr = FN_CREATE_FACTORY.load(Ordering::Acquire);
    if ptr == 0 {
        return HRESULT(-2147467259i32); // E_FAIL
    }
    let f: CreateDxgiFactoryFn = unsafe { std::mem::transmute(ptr) };
    let hr = unsafe { f(riid, pp_factory) };
    if hr.is_ok() && !pp_factory.is_null() {
        let fac = unsafe { *pp_factory };
        if !fac.is_null() {
            hook_factory_vtable(fac);
        }
    }
    hr
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn CreateDXGIFactory1(
    riid: *const GUID,
    pp_factory: *mut *mut c_void,
) -> HRESULT {
    init_real_dxgi_exports();
    let ptr = FN_CREATE_FACTORY1.load(Ordering::Acquire);
    if ptr == 0 {
        return HRESULT(-2147467259i32);
    }
    let f: CreateDxgiFactoryFn = unsafe { std::mem::transmute(ptr) };
    let hr = unsafe { f(riid, pp_factory) };
    if hr.is_ok() && !pp_factory.is_null() {
        let fac = unsafe { *pp_factory };
        if !fac.is_null() {
            hook_factory_vtable(fac);
        }
    }
    hr
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn CreateDXGIFactory2(
    flags: u32,
    riid: *const GUID,
    pp_factory: *mut *mut c_void,
) -> HRESULT {
    init_real_dxgi_exports();
    let ptr = FN_CREATE_FACTORY2.load(Ordering::Acquire);
    if ptr == 0 {
        return HRESULT(-2147467259i32);
    }
    let f: CreateDxgiFactory2Fn = unsafe { std::mem::transmute(ptr) };
    let hr = unsafe { f(flags, riid, pp_factory) };
    if hr.is_ok() && !pp_factory.is_null() {
        let fac = unsafe { *pp_factory };
        if !fac.is_null() {
            hook_factory_vtable(fac);
        }
    }
    hr
}

// ---------------------------------------------------------------------------
// COM Vtable Hooks (Factory -> SwapChain -> Present / Present1 / ResizeBuffers / ResizeBuffers1)
// ---------------------------------------------------------------------------

type CreateSwapChainFn = unsafe extern "system" fn(
    *mut c_void,
    *mut c_void,
    *mut DXGI_SWAP_CHAIN_DESC,
    *mut *mut c_void,
) -> HRESULT;

type CreateSwapChainForHwndFn = unsafe extern "system" fn(
    *mut c_void,
    *mut c_void,
    HWND,
    *const DXGI_SWAP_CHAIN_DESC1,
    *const c_void,
    *mut c_void,
    *mut *mut c_void,
) -> HRESULT;

type CreateSwapChainForCoreWindowFn = unsafe extern "system" fn(
    *mut c_void,
    *mut c_void,
    *mut c_void,
    *const DXGI_SWAP_CHAIN_DESC1,
    *mut c_void,
    *mut *mut c_void,
) -> HRESULT;

type CreateSwapChainForCompositionFn = unsafe extern "system" fn(
    *mut c_void,
    *mut c_void,
    *const DXGI_SWAP_CHAIN_DESC1,
    *mut c_void,
    *mut *mut c_void,
) -> HRESULT;

type PresentFn = unsafe extern "system" fn(*mut c_void, u32, u32) -> HRESULT;
type Present1Fn =
    unsafe extern "system" fn(*mut c_void, u32, u32, *const DXGI_PRESENT_PARAMETERS) -> HRESULT;
type ResizeBuffersFn =
    unsafe extern "system" fn(*mut c_void, u32, u32, u32, DXGI_FORMAT, u32) -> HRESULT;
type ResizeBuffers1Fn = unsafe extern "system" fn(
    *mut c_void,
    u32,
    u32,
    u32,
    DXGI_FORMAT,
    u32,
    *const u32,
    *const *mut c_void,
) -> HRESULT;

#[derive(Default)]
struct VtableHooks {
    factory_create_sc: HashMap<usize, usize>,
    factory_create_sc_hwnd: HashMap<usize, usize>,
    factory_create_sc_core: HashMap<usize, usize>,
    factory_create_sc_comp: HashMap<usize, usize>,
    sc_present: HashMap<usize, usize>,
    sc_present1: HashMap<usize, usize>,
    sc_resize: HashMap<usize, usize>,
    sc_resize1: HashMap<usize, usize>,
}

static VTABLE_HOOKS: OnceLock<Mutex<VtableHooks>> = OnceLock::new();

fn vtable_hooks() -> &'static Mutex<VtableHooks> {
    VTABLE_HOOKS.get_or_init(|| Mutex::new(VtableHooks::default()))
}

unsafe fn patch_vtable_slot(vtable: *mut usize, slot: usize, hook_fn: usize) -> Option<usize> {
    let slot_ptr = unsafe { vtable.add(slot) };
    let orig = unsafe { *slot_ptr };
    if orig == hook_fn || orig == 0 {
        return None;
    }
    let mut old_prot = 0u32;
    let ok = unsafe {
        VirtualProtect(
            slot_ptr.cast(),
            std::mem::size_of::<usize>(),
            PAGE_READWRITE,
            &mut old_prot,
        ) != 0
    };
    if !ok {
        return None;
    }
    unsafe {
        std::ptr::write_volatile(slot_ptr, hook_fn);
        let mut tmp = 0u32;
        let _ = VirtualProtect(
            slot_ptr.cast(),
            std::mem::size_of::<usize>(),
            old_prot,
            &mut tmp,
        );
    }
    Some(orig)
}

fn hook_factory_vtable(factory_raw: *mut c_void) {
    let Ok(mut hooks) = vtable_hooks().lock() else {
        return;
    };
    let vtable = unsafe { *(factory_raw as *const *mut usize) };
    if vtable.is_null() {
        return;
    }
    let vt_key = vtable as usize;

    // Slot 10: IDXGIFactory::CreateSwapChain
    if !hooks.factory_create_sc.contains_key(&vt_key) {
        if let Some(orig) =
            unsafe { patch_vtable_slot(vtable, 10, hooked_create_swapchain as *const () as usize) }
        {
            hooks.factory_create_sc.insert(vt_key, orig);
        }
    }

    // Check if the factory implements IDXGIFactory2:
    // Slot 15: CreateSwapChainForHwnd
    // Slot 16: CreateSwapChainForCoreWindow (UWP / Game Pass PC)
    // Slot 24: CreateSwapChainForComposition (DirectComposition)
    let unk = unsafe { IUnknown::from_raw_borrowed(&factory_raw) };
    if let Some(unk) = unk
        && let Ok(fac2) = unk.cast::<IDXGIFactory2>()
    {
        let vt2 = unsafe { *(fac2.as_raw() as *const *mut usize) };
        let vt2_key = vt2 as usize;
        if !vt2.is_null() {
            if !hooks.factory_create_sc_hwnd.contains_key(&vt2_key) {
                if let Some(orig) = unsafe {
                    patch_vtable_slot(
                        vt2,
                        15,
                        hooked_create_swapchain_for_hwnd as *const () as usize,
                    )
                } {
                    hooks.factory_create_sc_hwnd.insert(vt2_key, orig);
                }
            }
            if !hooks.factory_create_sc_core.contains_key(&vt2_key) {
                if let Some(orig) = unsafe {
                    patch_vtable_slot(
                        vt2,
                        16,
                        hooked_create_swapchain_for_core_window as *const () as usize,
                    )
                } {
                    hooks.factory_create_sc_core.insert(vt2_key, orig);
                }
            }
            if !hooks.factory_create_sc_comp.contains_key(&vt2_key) {
                if let Some(orig) = unsafe {
                    patch_vtable_slot(
                        vt2,
                        24,
                        hooked_create_swapchain_for_composition as *const () as usize,
                    )
                } {
                    hooks.factory_create_sc_comp.insert(vt2_key, orig);
                }
            }
        }
    }
}

thread_local! {
    static IN_CREATE_SC: Cell<bool> = const { Cell::new(false) };
    static IN_PRESENT: Cell<bool> = const { Cell::new(false) };
    static LAST_FRAME_END: Cell<Option<Instant>> = const { Cell::new(None) };
}

unsafe extern "system" fn hooked_create_swapchain(
    this: *mut c_void,
    p_device: *mut c_void,
    p_desc: *mut DXGI_SWAP_CHAIN_DESC,
    pp_swapchain: *mut *mut c_void,
) -> HRESULT {
    let vt_key = unsafe { *(this as *const usize) };
    let orig_ptr = vtable_hooks()
        .lock()
        .ok()
        .and_then(|h| h.factory_create_sc.get(&vt_key).copied())
        .unwrap_or(0);
    if orig_ptr == 0 {
        return HRESULT(-2147467259i32);
    }
    let orig: CreateSwapChainFn = unsafe { std::mem::transmute(orig_ptr) };

    let was_in = IN_CREATE_SC.with(|c| {
        let prev = c.get();
        c.set(true);
        prev
    });
    let hr = unsafe { orig(this, p_device, p_desc, pp_swapchain) };
    IN_CREATE_SC.with(|c| c.set(was_in));

    if !was_in && hr.is_ok() && !pp_swapchain.is_null() {
        let sc = unsafe { *pp_swapchain };
        let hwnd = if !p_desc.is_null() {
            unsafe { (*p_desc).OutputWindow.0 as HWND }
        } else {
            std::ptr::null_mut()
        };
        if !sc.is_null() && !p_device.is_null() {
            try_register_dx12_swapchain(sc, p_device, hwnd);
        }
    }
    hr
}

unsafe extern "system" fn hooked_create_swapchain_for_hwnd(
    this: *mut c_void,
    p_device: *mut c_void,
    hwnd: HWND,
    p_desc: *const DXGI_SWAP_CHAIN_DESC1,
    p_fs_desc: *const c_void,
    p_restrict: *mut c_void,
    pp_swapchain: *mut *mut c_void,
) -> HRESULT {
    let vt_key = unsafe { *(this as *const usize) };
    let orig_ptr = vtable_hooks()
        .lock()
        .ok()
        .and_then(|h| h.factory_create_sc_hwnd.get(&vt_key).copied())
        .unwrap_or(0);
    if orig_ptr == 0 {
        return HRESULT(-2147467259i32);
    }
    let orig: CreateSwapChainForHwndFn = unsafe { std::mem::transmute(orig_ptr) };

    let was_in = IN_CREATE_SC.with(|c| {
        let prev = c.get();
        c.set(true);
        prev
    });
    let hr = unsafe { orig(this, p_device, hwnd, p_desc, p_fs_desc, p_restrict, pp_swapchain) };
    IN_CREATE_SC.with(|c| c.set(was_in));

    if !was_in && hr.is_ok() && !pp_swapchain.is_null() {
        let sc = unsafe { *pp_swapchain };
        if !sc.is_null() && !p_device.is_null() {
            try_register_dx12_swapchain(sc, p_device, hwnd);
        }
    }
    hr
}

unsafe extern "system" fn hooked_create_swapchain_for_core_window(
    this: *mut c_void,
    p_device: *mut c_void,
    p_window: *mut c_void,
    p_desc: *const DXGI_SWAP_CHAIN_DESC1,
    p_restrict: *mut c_void,
    pp_swapchain: *mut *mut c_void,
) -> HRESULT {
    let vt_key = unsafe { *(this as *const usize) };
    let orig_ptr = vtable_hooks()
        .lock()
        .ok()
        .and_then(|h| h.factory_create_sc_core.get(&vt_key).copied())
        .unwrap_or(0);
    if orig_ptr == 0 {
        return HRESULT(-2147467259i32);
    }
    let orig: CreateSwapChainForCoreWindowFn = unsafe { std::mem::transmute(orig_ptr) };

    let was_in = IN_CREATE_SC.with(|c| {
        let prev = c.get();
        c.set(true);
        prev
    });
    let hr = unsafe { orig(this, p_device, p_window, p_desc, p_restrict, pp_swapchain) };
    IN_CREATE_SC.with(|c| c.set(was_in));

    if !was_in && hr.is_ok() && !pp_swapchain.is_null() {
        let sc = unsafe { *pp_swapchain };
        if !sc.is_null() && !p_device.is_null() {
            try_register_dx12_swapchain(sc, p_device, std::ptr::null_mut());
        }
    }
    hr
}

unsafe extern "system" fn hooked_create_swapchain_for_composition(
    this: *mut c_void,
    p_device: *mut c_void,
    p_desc: *const DXGI_SWAP_CHAIN_DESC1,
    p_restrict: *mut c_void,
    pp_swapchain: *mut *mut c_void,
) -> HRESULT {
    let vt_key = unsafe { *(this as *const usize) };
    let orig_ptr = vtable_hooks()
        .lock()
        .ok()
        .and_then(|h| h.factory_create_sc_comp.get(&vt_key).copied())
        .unwrap_or(0);
    if orig_ptr == 0 {
        return HRESULT(-2147467259i32);
    }
    let orig: CreateSwapChainForCompositionFn = unsafe { std::mem::transmute(orig_ptr) };

    let was_in = IN_CREATE_SC.with(|c| {
        let prev = c.get();
        c.set(true);
        prev
    });
    let hr = unsafe { orig(this, p_device, p_desc, p_restrict, pp_swapchain) };
    IN_CREATE_SC.with(|c| c.set(was_in));

    if !was_in && hr.is_ok() && !pp_swapchain.is_null() {
        let sc = unsafe { *pp_swapchain };
        if !sc.is_null() && !p_device.is_null() {
            try_register_dx12_swapchain(sc, p_device, std::ptr::null_mut());
        }
    }
    hr
}

// ---------------------------------------------------------------------------
// Per-SwapChain DX12 Overlay Context
// ---------------------------------------------------------------------------

struct SwapChainOverlayCtx {
    hwnd: usize,
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
    adapter3: Option<IDXGIAdapter3>,
    allocs: [ID3D12CommandAllocator; NUM_ALLOCS],
    alloc_fence: [u64; NUM_ALLOCS],
    cmd_list: ID3D12GraphicsCommandList,
    fence: ID3D12Fence,
    fence_val: u64,
    fence_event: HANDLE,
    frame_idx: usize,
    fps_last_time: Instant,
    fps_frames: u32,
    mem_last_time: Instant,
}

// SAFETY: Access is serialized through `SWAPCHAINS` mutex on the host render thread.
unsafe impl Send for SwapChainOverlayCtx {}

impl Drop for SwapChainOverlayCtx {
    fn drop(&mut self) {
        self.wait_idle();
        if !self.fence_event.0.is_null() {
            unsafe {
                let _ = CloseHandle(self.fence_event.0);
            }
        }
    }
}

impl SwapChainOverlayCtx {
    fn wait_for(&self, target: u64) {
        if target == 0 {
            return;
        }
        unsafe {
            if self.fence.GetCompletedValue() < target {
                if self.fence.SetEventOnCompletion(target, self.fence_event).is_ok() {
                    let _ = WaitForSingleObject(self.fence_event.0, INFINITE);
                }
            }
        }
    }

    fn wait_idle(&self) {
        self.wait_for(self.fence_val);
    }
}

#[derive(Default)]
struct SwapChainRegistry {
    ctxs: HashMap<usize, SwapChainOverlayCtx>,
    /// Fast alias map from any interface pointer (`IDXGISwapChain*` / `IDXGISwapChain3*`)
    /// to its canonical COM `IUnknown` identity key in `ctxs`.
    aliases: HashMap<usize, usize>,
}

impl SwapChainRegistry {
    fn resolve_key(&mut self, sc_raw: *mut c_void) -> Option<usize> {
        let ptr = sc_raw as usize;
        if self.ctxs.contains_key(&ptr) {
            return Some(ptr);
        }
        if let Some(&canon) = self.aliases.get(&ptr) {
            if self.ctxs.contains_key(&canon) {
                return Some(canon);
            }
        }
        let unk = unsafe { IUnknown::from_raw_borrowed(&sc_raw) }?;
        let canon = unk.cast::<IUnknown>().ok()?.as_raw() as usize;
        if self.ctxs.contains_key(&canon) {
            self.aliases.insert(ptr, canon);
            Some(canon)
        } else {
            None
        }
    }
}

static SWAPCHAINS: OnceLock<Mutex<SwapChainRegistry>> = OnceLock::new();

fn swapchains() -> &'static Mutex<SwapChainRegistry> {
    SWAPCHAINS.get_or_init(|| Mutex::new(SwapChainRegistry::default()))
}

fn query_adapter3_for_device(device: &ID3D12Device) -> Option<IDXGIAdapter3> {
    let create_fn = FN_CREATE_FACTORY1.load(Ordering::Acquire);
    if create_fn == 0 {
        return None;
    }
    let f: CreateDxgiFactoryFn = unsafe { std::mem::transmute(create_fn) };
    let mut raw: *mut c_void = std::ptr::null_mut();
    let hr = unsafe { f(&IDXGIFactory4::IID, &mut raw) };
    if hr.is_err() || raw.is_null() {
        return None;
    }
    let fac4: IDXGIFactory4 = unsafe { IDXGIFactory4::from_raw(raw) };
    let luid = unsafe { device.GetAdapterLuid() };
    unsafe { fac4.EnumAdapterByLuid::<IDXGIAdapter3>(luid).ok() }
}

fn query_process_ram_mb() -> u32 {
    let mut pmc = PROCESS_MEMORY_COUNTERS::default();
    let sz = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut pmc, sz) != 0 };
    if ok {
        (pmc.WorkingSetSize / (1024 * 1024)) as u32
    } else {
        0
    }
}

static PROXY_LOG_INIT: Once = Once::new();
static FIRST_PRESENT_LOGGED: AtomicBool = AtomicBool::new(false);

fn proxy_log(line: &str) {
    let stuff = menyoo_dx12::config::resolve_stuff_dir();
    let path = stuff.join("menyoo_proxy.log");
    let _ = std::fs::create_dir_all(&stuff);
    let mut fresh = false;
    PROXY_LOG_INIT.call_once(|| {
        fresh = true;
    });
    use std::io::Write;
    let file = if fresh {
        std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&path)
    } else {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
    };
    if let Ok(mut f) = file {
        let _ = writeln!(f, "{line}");
    }
}

fn current_exe_name() -> String {
    let mut buf = [0u16; 1024];
    let n = unsafe { GetModuleFileNameW(std::ptr::null_mut(), buf.as_mut_ptr(), buf.len() as u32) as usize };
    if n > 0 && n < buf.len() {
        String::from_utf16_lossy(&buf[..n])
    } else {
        "<unknown>".into()
    }
}

fn boot_menyoo_proxy_once() {
    PROXY_BOOTED.call_once(|| {
        let stuff_dir = DLL_DIR.get().map(|d| d.join("menyooStuff"));
        if !menyoo_dx12::enable_proxy_mode(stuff_dir) {
            return;
        }
        let open_vk = menyoo_dx12::open_key_vk();
        let stuff = menyoo_dx12::config::resolve_stuff_dir();
        let rvas_init = menyoo_dx12::trainer::RvaTable::load(&stuff);
        proxy_log(&format!(
            "[Menyoo DX12] Attached pid={} exe={} stuff={} chain={} open_vk={open_vk} (0x{open_vk:02X}) rvas_loaded={} rvas_count={}",
            std::process::id(),
            current_exe_name(),
            stuff.display(),
            CHAINED_BACKEND.get().map_or("System32\\dxgi.dll", String::as_str),
            rvas_init.loaded,
            rvas_init.populated_count(),
        ));
        // Always expose the main executable base read-only for the universal Live Memory Scanner
        // so scanning works immediately on ANY DX12 game (never installs hooks by itself!).
        let main_exe = unsafe { GetModuleHandleW(std::ptr::null()) as usize };
        if main_exe != 0 {
            menyoo_dx12::set_proxy_scan_base(main_exe);
        }
        // Start a lightweight background thread to auto-detect a matching PE image base when
        // a local `menyooStuff/rvas.json` has `main_tick_callsite` configured.
        // Never gives up during slow shader compilation: polls 500 ms for 60 s, then 2 s cleanly.
        if !BASE_SCAN_STARTED.swap(true, Ordering::Relaxed) {
            let _ = std::thread::Builder::new()
                .name("menyoo-dx12-base-scan".into())
                .spawn(|| {
                    let mut attempts = 0u32;
                    let mut verify_ran = false;
                    loop {
                        if menyoo_dx12::hook::is_installed() {
                            return;
                        }
                        let stuff = menyoo_dx12::config::resolve_stuff_dir();
                        let rvas = menyoo_dx12::trainer::RvaTable::load(&stuff);
                        if !rvas.loaded || rvas.main_tick_callsite == 0 {
                            proxy_log("[Menyoo DX12] Universal DX12 Mode (no active rvas.json hook configured).");
                            maybe_run_proxy_verify(0);
                            return;
                        }
                        if let Some(base) = menyoo_dx12::auto_detect_title_image_base(&rvas) {
                            menyoo_dx12::set_title_image_base(base);
                            proxy_log(&format!(
                                "[Menyoo DX12] Matched target PE base=0x{base:X} hook_installed={}",
                                menyoo_dx12::hook::is_installed()
                            ));
                            maybe_run_proxy_verify(base);
                            return;
                        }
                        attempts = attempts.saturating_add(1);
                        if attempts == 120 && !verify_ran {
                            verify_ran = true;
                            proxy_log("[Menyoo DX12] Target PE not mapped yet after 60s; continuing slow scan every 2s...");
                            maybe_run_proxy_verify(0);
                        }
                        std::thread::sleep(if attempts < 120 {
                            Duration::from_millis(500)
                        } else {
                            Duration::from_secs(2)
                        });
                    }
                });
        }
    });
}

/// Optional default-OFF self-check (`MENYOO_DX12_PROXY_VERIFY_DIR=<dir>`) that exercises
/// `RB + D-Pad Left` open/close/re-open and captures a GPU-composited PNG backbuffer proof.
fn maybe_run_proxy_verify(base: usize) {
    let Some(dir) = std::env::var_os("MENYOO_DX12_PROXY_VERIFY_DIR").filter(|v| !v.is_empty())
    else {
        return;
    };
    let dir = PathBuf::from(dir);
    let _ = std::fs::create_dir_all(&dir);
    // Wait for live 3D gameplay ticks & valid player ped before capturing proof screenshots.
    let deadline = Instant::now() + Duration::from_secs(90);
    while Instant::now() < deadline {
        let ticks = menyoo_dx12::hook::tick_count();
        let stuff = menyoo_dx12::config::resolve_stuff_dir();
        let rvas = menyoo_dx12::trainer::RvaTable::load(&stuff);
        let has_ped = base != 0
            && rvas.local_player_ped != 0
            && menyoo_dx12::trainer::safe_read::<u64>(base + rvas.local_player_ped as usize)
                .is_some_and(|p| p > 0x10000);
        if ticks >= 180 && has_ped {
            break;
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    std::thread::sleep(Duration::from_secs(4));

    const RB_LEFT: u32 = 0x800 | 0x100;
    const BTN_A: u32 = 0x4;
    let wait_png = |name: &str| -> bool {
        let p = dir.join(name);
        let _ = std::fs::remove_file(&p);
        menyoo_dx12::gpu::request_composited_png(p.clone());
        let dl = Instant::now() + Duration::from_secs(12);
        while Instant::now() < dl && menyoo_dx12::gpu::composited_png_pending() {
            std::thread::sleep(Duration::from_millis(80));
        }
        p.is_file() && std::fs::metadata(&p).map_or(false, |m| m.len() > 20_000)
    };

    // 1. Open with RB + D-Pad Left, release, capture GPU backbuffer PNG.
    let open1 = menyoo_dx12::feed_gamepad_buttons(RB_LEFT, true);
    let _ = menyoo_dx12::feed_gamepad_buttons(0, true);
    std::thread::sleep(Duration::from_millis(600));
    let png1 = wait_png("proxy_01_main.png");

    // 2. Press A to enter Players submenu (shows live XYZ & hook status), capture PNG.
    let _ = menyoo_dx12::feed_gamepad_buttons(BTN_A, true);
    let _ = menyoo_dx12::feed_gamepad_buttons(0, true);
    std::thread::sleep(Duration::from_millis(700));
    let png2 = wait_png("proxy_02_players.png");

    // 3. Close with RB + D-Pad Left, release, and re-open with RB + D-Pad Left!
    let closed = !menyoo_dx12::feed_gamepad_buttons(RB_LEFT, true);
    let _ = menyoo_dx12::feed_gamepad_buttons(0, true);
    let reopen = menyoo_dx12::feed_gamepad_buttons(RB_LEFT, true);
    let _ = menyoo_dx12::feed_gamepad_buttons(0, true);
    let _ = menyoo_dx12::feed_gamepad_buttons(RB_LEFT, true);
    let _ = menyoo_dx12::feed_gamepad_buttons(0, true);

    // 4. Optional First-Person Mode + Full New Features live GPU visual proof!
    let mut fp_report = String::new();
    if std::env::var_os("MENYOO_DX12_PROXY_PROBE_NEW5").is_some()
        && menyoo_dx12::hook::is_installed()
    {
        let stuff = menyoo_dx12::config::resolve_stuff_dir();
        let rvas = menyoo_dx12::trainer::RvaTable::load(&stuff);
        let fp_dl = Instant::now() + Duration::from_secs(75);
        while Instant::now() < fp_dl {
            if let Some((_, _, _, cam_p)) = menyoo_dx12::trainer::read_camera_mat34(base as u64, &rvas)
                && let Some(ped) = menyoo_dx12::trainer::safe_read::<u64>(base + rvas.local_player_ped as usize)
                && ped > 0x10000
                && let Some((_, _, _, ped_p)) = menyoo_dx12::trainer::read_entity_basis_and_pos(ped, &rvas)
            {
                let d2 = (cam_p[0] - ped_p[0]).powi(2)
                    + (cam_p[1] - ped_p[1]).powi(2)
                    + (cam_p[2] - ped_p[2]).powi(2);
                if d2 < 225.0 {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(300));
        }
        std::thread::sleep(Duration::from_secs(5));

        let mut log = String::new();
        // Clear any spawn lean scenario & nudge ped slightly back onto the open floor for clear full-body shots!
        if let Some(ped) = menyoo_dx12::trainer::safe_read::<u64>(base + rvas.local_player_ped as usize)
            && ped > 0x10000
            && let Some((_, fwd, _, ppos)) = menyoo_dx12::trainer::read_entity_basis_and_pos(ped, &rvas)
        {
            let flen = fwd[0].hypot(fwd[1]).max(0.001);
            let target = [ppos[0] - (fwd[0] / flen) * 1.4, ppos[1] - (fwd[1] / flen) * 1.4, ppos[2] + 0.15];
            menyoo_dx12::hook::enqueue(menyoo_dx12::hook::MainThreadCmd::Teleport(target));
            std::thread::sleep(Duration::from_millis(900));
        }

        // 1. Baseline full-body shot + Production Fat & Muscle & Scale Verification!
        let classified = menyoo_dx12::trainer::classify_body_morph_axes(base as u64, &rvas);
        log.push_str(&format!(
            "classified_axes: fat={} belly={} muscle={} all={} presets={}\n",
            classified.fat_ids.len(),
            classified.belly_ids.len(),
            classified.muscle_ids.len(),
            classified.all_ids.len(),
            classified.presets.len(),
        ));
        let _ = wait_png("p3_00_base.png");
        // Max Fat (+1.50 Fat, 0.00 Muscle)
        menyoo_dx12::hook::enqueue(menyoo_dx12::hook::MainThreadCmd::ApplyBodyFatMuscle { fat: 1.50, muscle: 0.0 });
        std::thread::sleep(Duration::from_millis(700));
        let _ = wait_png("p3_fat_max.png");
        // Shredded / Max Muscle (-0.85 Fat, +1.50 Muscle)
        menyoo_dx12::hook::enqueue(menyoo_dx12::hook::MainThreadCmd::ApplyBodyFatMuscle { fat: -0.85, muscle: 1.50 });
        std::thread::sleep(Duration::from_millis(700));
        let _ = wait_png("p3_muscle_max.png");
        // Skinny (-1.20 Fat, 0.00 Muscle)
        menyoo_dx12::hook::enqueue(menyoo_dx12::hook::MainThreadCmd::ApplyBodyFatMuscle { fat: -1.20, muscle: 0.0 });
        std::thread::sleep(Duration::from_millis(700));
        let _ = wait_png("p3_skinny.png");
        // Giant Scale (1.28x) + Reset!
        menyoo_dx12::hook::enqueue(menyoo_dx12::hook::MainThreadCmd::SetPedPhysiqueScale(1.28));
        std::thread::sleep(Duration::from_millis(650));
        let _ = wait_png("p3_scale_giant.png");
        menyoo_dx12::hook::enqueue(menyoo_dx12::hook::MainThreadCmd::ResetBodyMorphs);
        std::thread::sleep(Duration::from_millis(550));

        // 2. Production LOD Scale (0.15x Low vs 2.50x High vs 1.00x Reset)
        menyoo_dx12::hook::enqueue(menyoo_dx12::hook::MainThreadCmd::SetLodScale(0.15));
        std::thread::sleep(Duration::from_millis(800));
        let lod_low_ok = wait_png("p3_lod_low.png");
        menyoo_dx12::hook::enqueue(menyoo_dx12::hook::MainThreadCmd::SetLodScale(2.50));
        std::thread::sleep(Duration::from_millis(800));
        let lod_high_ok = wait_png("p3_lod_high.png");
        menyoo_dx12::hook::enqueue(menyoo_dx12::hook::MainThreadCmd::SetLodScale(1.0));
        std::thread::sleep(Duration::from_millis(400));
        log.push_str(&format!("lod_low={lod_low_ok} lod_high={lod_high_ok}\n"));

        // 3. Production Outfit-by-Numeric-ID (`#15` -> black tee + blue shorts!)
        let outfits = menyoo_dx12::trainer::scan_live_player_outfits(base as u64, &rvas);
        log.push_str(&format!("live_outfits_count={}\n", outfits.len()));
        if let Some((idx, hash32)) = menyoo_dx12::trainer::resolve_outfit_id_input("#15", &outfits) {
            menyoo_dx12::hook::enqueue(menyoo_dx12::hook::MainThreadCmd::ApplyPedOutfitHandle(hash32));
            std::thread::sleep(Duration::from_millis(2100));
            let ok = wait_png("p3_outfit_id15.png");
            log.push_str(&format!("outfit_id_15: idx={idx:?} hash={hash32:#010x} png={ok}\n"));
        }

        // 4. Production Disable All NPCs + Traffic (verify 0 crashes & clean restore!)
        let prev_ex = menyoo_dx12::hook::active_loop_mask_ex();
        menyoo_dx12::hook::set_loop_mask_ex(
            prev_ex | menyoo_dx12::hook::LOOP_EX_DISABLE_NPCS | menyoo_dx12::hook::LOOP_EX_DISABLE_TRAFFIC,
        );
        std::thread::sleep(Duration::from_millis(900));
        menyoo_dx12::hook::set_loop_mask_ex(prev_ex);
        menyoo_dx12::hook::enqueue(menyoo_dx12::hook::MainThreadCmd::SetPedDensity(1.0));
        menyoo_dx12::hook::enqueue(menyoo_dx12::hook::MainThreadCmd::SetVehDensity(1.0));
        std::thread::sleep(Duration::from_millis(300));
        log.push_str("disable_npcs_traffic_ok=true\n");

        // 5. Production Player Skin Changer (swap to alternate player ped, scan its outfits, apply one, restore original!)
        let peds = menyoo_dx12::trainer::scan_live_ped_catalog(base as u64, &rvas);
        let cur_ped_before = menyoo_dx12::trainer::safe_read::<u64>(base + rvas.local_player_ped as usize).unwrap_or(0);
        let cur_h64 = (cur_ped_before > 0x10000)
            .then(|| menyoo_dx12::trainer::safe_read::<u64>((cur_ped_before + 0x20) as usize))
            .flatten()
            .filter(|&mi| mi > 0x10000)
            .and_then(|mi| menyoo_dx12::trainer::safe_read::<u64>((mi + 0x60) as usize))
            .unwrap_or(0);
        if let Some(target_skin) = peds.iter().find(|p| p.hash64 != 0 && p.hash64 != cur_h64 && p.name.contains("Player") && p.name.contains("Loaded")).cloned() {
            let seq0 = menyoo_dx12::hook::player_skin_swap_seq();
            menyoo_dx12::hook::enqueue(menyoo_dx12::hook::MainThreadCmd::SetPlayerSkinHash64(target_skin.hash64));
            let sdl = Instant::now() + Duration::from_secs(7);
            while Instant::now() < sdl && menyoo_dx12::hook::player_skin_swap_seq() == seq0 {
                std::thread::sleep(Duration::from_millis(120));
            }
            std::thread::sleep(Duration::from_millis(2200));
            let skin_ok = wait_png("p3_skin_alt_player.png");
            let alt_outfits = menyoo_dx12::trainer::scan_live_player_outfits(base as u64, &rvas);
            let mut alt_outfit_ok = false;
            if let Some(lo) = alt_outfits.get(10).or_else(|| alt_outfits.first()) {
                menyoo_dx12::hook::enqueue(menyoo_dx12::hook::MainThreadCmd::ApplyPedOutfitHandle(lo.handle));
                std::thread::sleep(Duration::from_millis(2100));
                alt_outfit_ok = wait_png("p3_skin_alt_outfit.png");
            }
            log.push_str(&format!(
                "skin_alt={} ({:#x}) png={skin_ok} alt_outfits={} alt_outfit_png={alt_outfit_ok}\n",
                target_skin.name,
                target_skin.hash64,
                alt_outfits.len(),
            ));
            let seq_r = menyoo_dx12::hook::player_skin_swap_seq();
            menyoo_dx12::hook::enqueue(menyoo_dx12::hook::MainThreadCmd::RestoreOriginalPlayerSkin);
            let rdl = Instant::now() + Duration::from_secs(7);
            while Instant::now() < rdl && menyoo_dx12::hook::player_skin_swap_seq() == seq_r {
                std::thread::sleep(Duration::from_millis(120));
            }
            std::thread::sleep(Duration::from_millis(1800));
            let rest_ok = wait_png("p3_skin_restored.png");
            log.push_str(&format!("skin_restored seq={} png={rest_ok}\n", menyoo_dx12::hook::player_skin_swap_seq()));
        }
        fp_report = log;
    } else if std::env::var_os("MENYOO_DX12_PROXY_VERIFY_FP").is_some()
        && menyoo_dx12::hook::is_installed()
    {
        // Wait until live 3rd-person gameplay begins (camera lands < 15m behind local player ped!).
        let stuff = menyoo_dx12::config::resolve_stuff_dir();
        let rvas = menyoo_dx12::trainer::RvaTable::load(&stuff);
        let fp_dl = Instant::now() + Duration::from_secs(75);
        while Instant::now() < fp_dl {
            if let Some((_, _, _, cam_p)) = menyoo_dx12::trainer::read_camera_mat34(base as u64, &rvas)
                && let Some(ped) = menyoo_dx12::trainer::safe_read::<u64>(base + rvas.local_player_ped as usize)
                && ped > 0x10000
                && let Some((_, _, _, ped_p)) = menyoo_dx12::trainer::read_entity_basis_and_pos(ped, &rvas)
            {
                let d2 = (cam_p[0] - ped_p[0]).powi(2)
                    + (cam_p[1] - ped_p[1]).powi(2)
                    + (cam_p[2] - ped_p[2]).powi(2);
                if d2 < 225.0 {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(300));
        }
        // Let fade-in finish completely into bright daylight 3D gameplay!
        std::thread::sleep(Duration::from_secs(5));

        let read_ped_pos = || -> Option<[f32; 3]> {
            let ped = menyoo_dx12::trainer::safe_read::<u64>(base + rvas.local_player_ped as usize)?;
            (ped > 0x10000)
                .then(|| menyoo_dx12::trainer::read_entity_basis_and_pos(ped, &rvas).map(|t| t.3))
                .flatten()
        };
        let read_clock_paused = || -> u8 {
            if rvas.clock_pause_flag != 0 {
                menyoo_dx12::trainer::safe_read::<u8>(base + rvas.clock_pause_flag as usize).unwrap_or(255)
            } else {
                255
            }
        };

        // 4a. Third-Person baseline -> First-Person On-Foot -> Solo OFF Teardown Verify!
        let fp1 = wait_png("t01_third_person.png");
        let w0 = menyoo_dx12::hook::first_person_write_count();
        menyoo_dx12::hook::set_first_person_params(0.66, 0.14, 82.0, true, 0);
        let prev_ex = menyoo_dx12::hook::active_loop_mask_ex();
        menyoo_dx12::hook::set_loop_mask_ex(prev_ex | menyoo_dx12::hook::LOOP_EX_FIRST_PERSON);
        std::thread::sleep(Duration::from_millis(1200));
        let fp2 = wait_png("t02_first_person.png");
        let w1 = menyoo_dx12::hook::first_person_write_count();
        menyoo_dx12::hook::set_loop_mask_ex(prev_ex);
        std::thread::sleep(Duration::from_millis(900));
        let fp_restored = wait_png("t02b_fp_restored.png");

        // 4b. Detached Photo / Drone FreeCam (detach + rise +7.5m!)
        menyoo_dx12::hook::reset_detached_cam_seed();
        menyoo_dx12::hook::set_loop_mask_ex(prev_ex | menyoo_dx12::hook::LOOP_EX_DETACHED_CAM);
        std::thread::sleep(Duration::from_millis(500));
        let det_seeded = menyoo_dx12::hook::detached_cam_pos().is_some();
        let det_nudged = menyoo_dx12::hook::nudge_detached_cam(0.0, 0.0, 7.5);
        std::thread::sleep(Duration::from_millis(700));
        let fp_det = wait_png("t03_detached_photo_cam.png");
        menyoo_dx12::hook::set_loop_mask_ex(prev_ex);
        std::thread::sleep(Duration::from_millis(600));

        // 4c. Freeze World (Mannequin Photo Mode) ON -> verify clock=1 -> Solo OFF -> verify clock=0!
        menyoo_dx12::hook::set_loop_mask_ex(prev_ex | menyoo_dx12::hook::LOOP_EX_FREEZE_WORLD);
        std::thread::sleep(Duration::from_millis(600));
        let freeze_clk_on = read_clock_paused();
        menyoo_dx12::hook::set_loop_mask_ex(prev_ex);
        std::thread::sleep(Duration::from_millis(700));
        let freeze_clk_off = read_clock_paused();

        // 4d. Enable Player God Mode, then test Grapple Pull + Orbital Strike + Hulk Ground Slam!
        menyoo_dx12::hook::enqueue(menyoo_dx12::hook::MainThreadCmd::SetPlayerGodMode(true));
        std::thread::sleep(Duration::from_millis(300));
        let exec_before = menyoo_dx12::hook::executed_count();

        let pos_before_grapple = read_ped_pos();
        for _ in 0..8 {
            menyoo_dx12::hook::enqueue(menyoo_dx12::hook::MainThreadCmd::GrapplePullNow);
            std::thread::sleep(Duration::from_millis(75));
        }
        std::thread::sleep(Duration::from_millis(350));
        let pos_after_grapple = read_ped_pos();
        let grapple_dist = match (pos_before_grapple, pos_after_grapple) {
            (Some(a), Some(b)) => ((b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2) + (b[2] - a[2]).powi(2)).sqrt(),
            _ => 0.0,
        };

        menyoo_dx12::hook::enqueue(menyoo_dx12::hook::MainThreadCmd::OrbitalStrikeAtCrosshair);
        std::thread::sleep(Duration::from_millis(350));
        let fp_orb = wait_png("t04_orbital_strike.png");

        menyoo_dx12::hook::enqueue(menyoo_dx12::hook::MainThreadCmd::HulkGroundSlam);
        std::thread::sleep(Duration::from_millis(500));

        // 4e. Steal Nearest Car FIRST (before blowing up nearby cars!) + Vehicle Driver & Hood First-Person POV!
        let nearby_veh_count = read_ped_pos()
            .map(|p| {
                menyoo_dx12::trainer::find_nearby_entities_in_pool(
                    base as u64,
                    &rvas,
                    rvas.vehicle_pool,
                    p,
                    220.0,
                    &[],
                    16,
                )
                .len()
            })
            .unwrap_or(0);
        menyoo_dx12::hook::enqueue(menyoo_dx12::hook::MainThreadCmd::StealNearestVehicle);
        std::thread::sleep(Duration::from_millis(2000));
        let in_veh_after_steal = rvas.current_vehicle != 0
            && menyoo_dx12::trainer::safe_read::<u64>(base + rvas.current_vehicle as usize)
                .is_some_and(|v| v > 0x10000);
        // Capture Vehicle Driver-Seat First-Person (mode=0) AND Hood Cam (mode=1)!
        menyoo_dx12::hook::set_first_person_params(0.66, 0.14, 82.0, true, 0);
        menyoo_dx12::hook::set_loop_mask_ex(prev_ex | menyoo_dx12::hook::LOOP_EX_FIRST_PERSON);
        std::thread::sleep(Duration::from_millis(1200));
        let fp_veh_driver = wait_png("t05_vehicle_driver_fp.png");
        menyoo_dx12::hook::set_first_person_params(0.66, 0.14, 82.0, true, 1);
        std::thread::sleep(Duration::from_millis(700));
        let fp_veh_hood = wait_png("t06_vehicle_hood_fp.png");
        menyoo_dx12::hook::set_loop_mask_ex(prev_ex);
        std::thread::sleep(Duration::from_millis(500));

        // 4f. Mayhem Traffic + Launch Looked-At Car + Explode Looked-At Car!
        menyoo_dx12::hook::set_loop_mask_ex(prev_ex | menyoo_dx12::hook::LOOP_EX_MAYHEM_TRAFFIC);
        std::thread::sleep(Duration::from_millis(800));
        menyoo_dx12::hook::enqueue(menyoo_dx12::hook::MainThreadCmd::LaunchLookedAtVehicle);
        std::thread::sleep(Duration::from_millis(300));
        menyoo_dx12::hook::enqueue(menyoo_dx12::hook::MainThreadCmd::ExplodeLookedAtVehicle);
        std::thread::sleep(Duration::from_millis(450));
        menyoo_dx12::hook::set_loop_mask_ex(prev_ex);
        std::thread::sleep(Duration::from_millis(400));
        let exec_after = menyoo_dx12::hook::executed_count();

        fp_report = format!(
            "fp1={fp1}\nfp2={fp2}\nfp_restored={fp_restored}\nfp_writes={}\ndet_seeded={det_seeded}\ndet_nudged={det_nudged}\nfp_det={fp_det}\nfreeze_clk_on={freeze_clk_on}\nfreeze_clk_off={freeze_clk_off}\ngrapple_dist_m={grapple_dist:.2}\nfp_orb={fp_orb}\nnearby_veh_count={nearby_veh_count}\nin_veh_after_steal={in_veh_after_steal}\nfp_veh_driver={fp_veh_driver}\nfp_veh_hood={fp_veh_hood}\ncmds_executed={}\n",
            w1.saturating_sub(w0),
            exec_after.saturating_sub(exec_before),
        );
    }

    let report = format!(
        "base={base:#x}\nhook_installed={}\nticks={}\nrb_left_open1={open1}\nrb_left_close={closed}\nrb_left_reopen={reopen}\npng1={png1}\npng2={png2}\n{fp_report}",
        menyoo_dx12::hook::is_installed(),
        menyoo_dx12::hook::tick_count(),
    );
    let _ = std::fs::write(dir.join("proxy_verify.txt"), report);
}

fn try_register_dx12_swapchain(sc_raw: *mut c_void, device_or_queue: *mut c_void, hwnd: HWND) {
    // Only attach to DirectX 12 swapchains whose `pDevice` is a DIRECT `ID3D12CommandQueue`
    // (leaves D3D11/D3D10/compute/copy callers 100% untouched!).
    let Some(dev_unk) = (unsafe { IUnknown::from_raw_borrowed(&device_or_queue) }) else {
        return;
    };
    let Ok(queue) = dev_unk.cast::<ID3D12CommandQueue>() else {
        return;
    };
    if unsafe { queue.GetDesc().Type } != D3D12_COMMAND_LIST_TYPE_DIRECT {
        return;
    }
    let mut device_opt: Option<ID3D12Device> = None;
    if unsafe { queue.GetDevice(&mut device_opt) }.is_err() {
        return;
    }
    let Some(device) = device_opt else {
        return;
    };
    let Some(sc_unk) = (unsafe { IUnknown::from_raw_borrowed(&sc_raw) }) else {
        return;
    };
    let Ok(swapchain3) = sc_unk.cast::<IDXGISwapChain3>() else {
        return;
    };
    let canon_key = sc_unk
        .cast::<IUnknown>()
        .map_or(sc_raw as usize, |u| u.as_raw() as usize);

    boot_menyoo_proxy_once();

    // Create isolated command allocators, list & fence so we never interfere with host lists.
    let mut allocs_vec = Vec::with_capacity(NUM_ALLOCS);
    for _ in 0..NUM_ALLOCS {
        let Ok(a) = (unsafe {
            device.CreateCommandAllocator::<ID3D12CommandAllocator>(D3D12_COMMAND_LIST_TYPE_DIRECT)
        }) else {
            return;
        };
        allocs_vec.push(a);
    }
    let Ok(allocs): Result<[ID3D12CommandAllocator; NUM_ALLOCS], _> = allocs_vec.try_into() else {
        return;
    };
    let Ok(cmd_list) = (unsafe {
        device.CreateCommandList::<_, _, ID3D12GraphicsCommandList>(
            0,
            D3D12_COMMAND_LIST_TYPE_DIRECT,
            &allocs[0],
            None,
        )
    }) else {
        return;
    };
    let _ = unsafe { cmd_list.Close() };
    let Ok(fence) = (unsafe { device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) }) else {
        return;
    };
    let ev_raw = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
    if ev_raw.is_null() {
        return;
    }

    // If the caller created via CoreWindow or without passing HWND, still attempt `GetHwnd()`.
    let hwnd = if !hwnd.is_null() {
        hwnd
    } else if let Ok(sc1) = sc_unk.cast::<IDXGISwapChain1>() {
        unsafe { sc1.GetHwnd().map_or(std::ptr::null_mut(), |h| h.0 as HWND) }
    } else {
        std::ptr::null_mut()
    };
    if !hwnd.is_null() {
        install_wheel_subclass(hwnd);
    }

    // Hook IDXGISwapChain::Present (8), ResizeBuffers (13), Present1 (22), ResizeBuffers1 (39).
    if let Ok(mut hooks) = vtable_hooks().lock() {
        let vt = unsafe { *(sc_raw as *const *mut usize) };
        let vt_key = vt as usize;
        if !vt.is_null() {
            if !hooks.sc_present.contains_key(&vt_key) {
                if let Some(orig) =
                    unsafe { patch_vtable_slot(vt, 8, hooked_present as *const () as usize) }
                {
                    hooks.sc_present.insert(vt_key, orig);
                }
            }
            if !hooks.sc_resize.contains_key(&vt_key) {
                if let Some(orig) =
                    unsafe { patch_vtable_slot(vt, 13, hooked_resize_buffers as *const () as usize) }
                {
                    hooks.sc_resize.insert(vt_key, orig);
                }
            }
        }
        if let Ok(sc1) = sc_unk.cast::<IDXGISwapChain1>() {
            let vt1 = unsafe { *(sc1.as_raw() as *const *mut usize) };
            let vt1_key = vt1 as usize;
            if !vt1.is_null() && !hooks.sc_present1.contains_key(&vt1_key) {
                if let Some(orig) =
                    unsafe { patch_vtable_slot(vt1, 22, hooked_present1 as *const () as usize) }
                {
                    hooks.sc_present1.insert(vt1_key, orig);
                }
            }
        }
        let vt3 = unsafe { *(swapchain3.as_raw() as *const *mut usize) };
        let vt3_key = vt3 as usize;
        if !vt3.is_null() && !hooks.sc_resize1.contains_key(&vt3_key) {
            if let Some(orig) =
                unsafe { patch_vtable_slot(vt3, 39, hooked_resize_buffers1 as *const () as usize) }
            {
                hooks.sc_resize1.insert(vt3_key, orig);
            }
        }
    }

    let adapter3 = query_adapter3_for_device(&device);
    let sc3_raw = swapchain3.as_raw() as usize;
    drop(swapchain3); // Never hold a strong COM ref on the game's swapchain!
    let now = Instant::now();
    let hwnd_key = hwnd as usize;
    if let Ok(mut reg) = swapchains().lock() {
        // Evict any superseded swapchain context on the same HWND (e.g. resolution/HDR recreate)
        // so old GPU allocators & device refs are freed cleanly.
        if hwnd_key != 0 {
            let stale_keys: Vec<usize> = reg
                .ctxs
                .iter()
                .filter_map(|(&k, v)| (v.hwnd == hwnd_key && k != canon_key).then_some(k))
                .collect();
            for k in stale_keys {
                reg.ctxs.remove(&k);
                reg.aliases.retain(|_, v| *v != k);
            }
        }
        reg.aliases.insert(sc_raw as usize, canon_key);
        reg.aliases.insert(sc3_raw, canon_key);
        reg.ctxs.insert(
            canon_key,
            SwapChainOverlayCtx {
                hwnd: hwnd_key,
                device,
                queue,
                adapter3,
                allocs,
                alloc_fence: [0; NUM_ALLOCS],
                cmd_list,
                fence,
                fence_val: 0,
                fence_event: HANDLE(ev_raw),
                frame_idx: 0,
                fps_last_time: now,
                fps_frames: 0,
                mem_last_time: now - Duration::from_secs(1),
            },
        );
    }
}

fn transition_barrier(
    res: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                pResource: unsafe { std::mem::transmute_copy(res) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

fn composite_on_swapchain(sc_raw: *mut c_void) {
    menyoo_dx12::note_present_frame();
    if !FIRST_PRESENT_LOGGED.swap(true, Ordering::Relaxed) {
        proxy_log("[Menyoo DX12] SwapChain Present active — overlay ready! Press your open key (default F7) or RB + D-Pad Left.");
    }

    let Ok(mut reg) = swapchains().lock() else {
        return;
    };
    let Some(key) = reg.resolve_key(sc_raw) else {
        return;
    };
    let Some(ctx) = reg.ctxs.get_mut(&key) else {
        return;
    };

    // Keep live FPS, frametime, VRAM & system RAM HUD accurate on every DX12 game!
    ctx.fps_frames = ctx.fps_frames.saturating_add(1);
    let elapsed = ctx.fps_last_time.elapsed();
    if elapsed >= Duration::from_millis(250) {
        let secs = elapsed.as_secs_f32().max(0.001);
        let fps = ctx.fps_frames as f32 / secs;
        let frame_ms = 1000.0 / fps.max(0.1);
        let mut snap = menyoo_dx12::host_bridge::latest_perf();
        snap.fps = fps;
        snap.frame_ms = frame_ms;
        if ctx.mem_last_time.elapsed() >= Duration::from_millis(500) {
            if let Some(ref adapter) = ctx.adapter3 {
                let mut vmi = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
                if unsafe {
                    adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut vmi)
                }
                .is_ok()
                {
                    snap.vram_used_mb = (vmi.CurrentUsage / (1024 * 1024)) as u32;
                    snap.vram_budget_mb = (vmi.Budget / (1024 * 1024)) as u32;
                }
            }
            snap.ram_ws_mb = query_process_ram_mb();
            ctx.mem_last_time = Instant::now();
        }
        menyoo_dx12::host_bridge::update_perf(snap);
        ctx.fps_last_time = Instant::now();
        ctx.fps_frames = 0;
    }

    let want_postfx = menyoo_dx12::live_postfx_params().is_some();
    let want_overlay = menyoo_dx12::has_overlay_to_draw();
    if !want_postfx && !want_overlay {
        return;
    }

    let slot = ctx.frame_idx % NUM_ALLOCS;
    ctx.wait_for(ctx.alloc_fence[slot]);

    let Some(sc_unk) = (unsafe { IUnknown::from_raw_borrowed(&sc_raw) }) else {
        return;
    };
    let Ok(swapchain3) = sc_unk.cast::<IDXGISwapChain3>() else {
        return;
    };
    let back_idx = unsafe { swapchain3.GetCurrentBackBufferIndex() };
    let Ok(back) = (unsafe { swapchain3.GetBuffer::<ID3D12Resource>(back_idx) }) else {
        return;
    };
    let desc = unsafe { back.GetDesc() };
    let format = menyoo_dx12::d3d12_quad::normalize_rtv_format(desc.Format);
    let size = (desc.Width as u32, desc.Height);
    if size.0 == 0 || size.1 == 0 {
        return;
    }

    if unsafe { ctx.allocs[slot].Reset() }.is_err() {
        return;
    }
    if unsafe { ctx.cmd_list.Reset(&ctx.allocs[slot], None) }.is_err() {
        return;
    }

    let b_in = transition_barrier(&back, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_RENDER_TARGET);
    unsafe { ctx.cmd_list.ResourceBarrier(&[b_in]) };

    let mut drew = false;
    if want_postfx {
        drew |= menyoo_dx12::record_present_postfx(&ctx.device, &ctx.cmd_list, &back, format);
    }
    if want_overlay {
        drew |= menyoo_dx12::record_present_overlay(&ctx.device, &ctx.cmd_list, &back, format, size);
    }

    let b_out = transition_barrier(&back, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_PRESENT);
    unsafe { ctx.cmd_list.ResourceBarrier(&[b_out]) };

    if unsafe { ctx.cmd_list.Close() }.is_ok() && drew {
        let lists: [Option<ID3D12CommandList>; 1] = [Some(ctx.cmd_list.clone().into())];
        unsafe { ctx.queue.ExecuteCommandLists(&lists) };
        ctx.fence_val = ctx.fence_val.wrapping_add(1);
        let _ = unsafe { ctx.queue.Signal(&ctx.fence, ctx.fence_val) };
        ctx.alloc_fence[slot] = ctx.fence_val;
        ctx.frame_idx = ctx.frame_idx.wrapping_add(1);
    }
}

/// Hybrid sleep + micro-spin frame pacer honoring Menyoo's universal Frame Rate Cap
/// across every DirectX 12 title. Called after `Present` with zero locks held.
fn pace_fps_cap() {
    let cap = menyoo_dx12::fps_cap();
    if cap == 0 {
        LAST_FRAME_END.with(|c| c.set(None));
        return;
    }
    let target = Duration::from_nanos(1_000_000_000 / u64::from(cap.max(1)));
    let now = Instant::now();
    let prev = LAST_FRAME_END.with(|c| c.get());
    if let Some(prev) = prev {
        let deadline = prev + target;
        if deadline > now {
            let rem = deadline - now;
            if rem > Duration::from_millis(2) {
                std::thread::sleep(rem - Duration::from_millis(2));
            }
            while Instant::now() < deadline {
                std::hint::spin_loop();
            }
        }
    }
    LAST_FRAME_END.with(|c| c.set(Some(Instant::now())));
}

const DXGI_PRESENT_TEST_FLAG: u32 = 0x1;

unsafe extern "system" fn hooked_present(
    this: *mut c_void,
    sync_interval: u32,
    flags: u32,
) -> HRESULT {
    let vt_key = unsafe { *(this as *const usize) };
    let orig_ptr = vtable_hooks()
        .lock()
        .ok()
        .and_then(|h| h.sc_present.get(&vt_key).copied())
        .unwrap_or(0);
    if orig_ptr == 0 {
        return HRESULT(-2147467259i32);
    }
    let orig: PresentFn = unsafe { std::mem::transmute(orig_ptr) };

    let is_test = (flags & DXGI_PRESENT_TEST_FLAG) != 0;
    let was_in = IN_PRESENT.with(|c| {
        let prev = c.get();
        c.set(true);
        prev
    });
    if !was_in && !is_test {
        composite_on_swapchain(this);
    }
    let hr = unsafe { orig(this, sync_interval, flags) };
    IN_PRESENT.with(|c| c.set(was_in));
    if !was_in && !is_test && hr.is_ok() {
        pace_fps_cap();
    }
    hr
}

unsafe extern "system" fn hooked_present1(
    this: *mut c_void,
    sync_interval: u32,
    flags: u32,
    present_params: *const DXGI_PRESENT_PARAMETERS,
) -> HRESULT {
    let vt_key = unsafe { *(this as *const usize) };
    let orig_ptr = vtable_hooks()
        .lock()
        .ok()
        .and_then(|h| h.sc_present1.get(&vt_key).copied())
        .unwrap_or(0);
    if orig_ptr == 0 {
        return HRESULT(-2147467259i32);
    }
    let orig: Present1Fn = unsafe { std::mem::transmute(orig_ptr) };

    let is_test = (flags & DXGI_PRESENT_TEST_FLAG) != 0;
    let was_in = IN_PRESENT.with(|c| {
        let prev = c.get();
        c.set(true);
        prev
    });
    if !was_in && !is_test {
        composite_on_swapchain(this);
    }
    let hr = unsafe { orig(this, sync_interval, flags, present_params) };
    IN_PRESENT.with(|c| c.set(was_in));
    if !was_in && !is_test && hr.is_ok() {
        pace_fps_cap();
    }
    hr
}

fn drain_swapchain_before_resize(sc_raw: *mut c_void) {
    if let Ok(mut reg) = swapchains().lock()
        && let Some(key) = reg.resolve_key(sc_raw)
        && let Some(ctx) = reg.ctxs.get(&key)
    {
        ctx.wait_idle();
    }
}

unsafe extern "system" fn hooked_resize_buffers(
    this: *mut c_void,
    buffer_count: u32,
    width: u32,
    height: u32,
    new_format: DXGI_FORMAT,
    flags: u32,
) -> HRESULT {
    drain_swapchain_before_resize(this);
    let vt_key = unsafe { *(this as *const usize) };
    let orig_ptr = vtable_hooks()
        .lock()
        .ok()
        .and_then(|h| h.sc_resize.get(&vt_key).copied())
        .unwrap_or(0);
    if orig_ptr == 0 {
        return HRESULT(-2147467259i32);
    }
    let orig: ResizeBuffersFn = unsafe { std::mem::transmute(orig_ptr) };
    unsafe { orig(this, buffer_count, width, height, new_format, flags) }
}

unsafe extern "system" fn hooked_resize_buffers1(
    this: *mut c_void,
    buffer_count: u32,
    width: u32,
    height: u32,
    new_format: DXGI_FORMAT,
    swapchain_flags: u32,
    p_creation_node_mask: *const u32,
    pp_present_queue: *const *mut c_void,
) -> HRESULT {
    drain_swapchain_before_resize(this);
    let vt_key = unsafe { *(this as *const usize) };
    let orig_ptr = vtable_hooks()
        .lock()
        .ok()
        .and_then(|h| h.sc_resize1.get(&vt_key).copied())
        .unwrap_or(0);
    if orig_ptr == 0 {
        return HRESULT(-2147467259i32);
    }
    let orig: ResizeBuffers1Fn = unsafe { std::mem::transmute(orig_ptr) };
    unsafe {
        orig(
            this,
            buffer_count,
            width,
            height,
            new_format,
            swapchain_flags,
            p_creation_node_mask,
            pp_present_queue,
        )
    }
}

// ---------------------------------------------------------------------------
// HWND Subclass for Smooth Mouse-Wheel Scrolling & Open-Menu Key Suppression
// ---------------------------------------------------------------------------

static ORIG_WNDPROCS: OnceLock<Mutex<HashMap<usize, isize>>> = OnceLock::new();

fn orig_wndprocs() -> &'static Mutex<HashMap<usize, isize>> {
    ORIG_WNDPROCS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn install_wheel_subclass(hwnd: HWND) {
    let key = hwnd as usize;
    let Ok(mut map) = orig_wndprocs().lock() else {
        return;
    };
    if map.contains_key(&key) {
        return;
    }
    let prev = unsafe { SetWindowLongPtrW(hwnd, GWLP_WNDPROC, proxy_wndproc as *const () as isize) };
    if prev != 0 {
        map.insert(key, prev);
    }
}

unsafe extern "system" fn proxy_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_MOUSEWHEEL {
        let delta = ((wparam >> 16) as u16) as i16 as i32;
        menyoo_dx12::notify_mouse_wheel(delta);
        if menyoo_dx12::is_open() {
            return 0;
        }
    }
    if matches!(msg, WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP) {
        if menyoo_dx12::blocks_key((wparam & 0xFF) as u8) {
            return 0;
        }
    }
    if msg == WM_CHAR && menyoo_dx12::is_open() {
        return 0;
    }
    let prev = orig_wndprocs()
        .lock()
        .ok()
        .and_then(|m| m.get(&(hwnd as usize)).copied())
        .unwrap_or(0);
    if prev != 0 {
        let f: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT =
            unsafe { std::mem::transmute(prev) };
        return unsafe { CallWindowProcW(Some(f), hwnd, msg, wparam, lparam) };
    }
    0
}
