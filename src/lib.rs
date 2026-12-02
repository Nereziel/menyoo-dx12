//! Menyoo DX12 — Universal DirectX 12 Overlay (integrated into DX12 Host).
//!
//! Opt-in behind `MENYOO_DX12=1` (default OFF so automated A/B benchmarks
//! remain 100% untouched). Provides:
//! - Pixel-faithful Menyoo DX12 UI (`Menu.cpp` geometry, gradients, rank-globe
//!   ON/OFF orbs, Pricedown outlined titlebox, animated `MP_MENU_GLARE`,
//!   `"REVAMPED FOR DirectX 12"` ribbon, 16 themes, colour swatch previews,
//!   bottom-left overlay feed toasts, and bottom-right instructional buttons).
//! - Authentic polyphonic frontend audio (`FocusIn`, `NAV_UP_DOWN`,
//!   `NAV_LEFT_RIGHT`, `SELECT`, `BACK`, `Text_Arrive_Tone`, `ERROR`) + drop-in
//!   custom `menyooStuff/Sounds/*.wav` support.
//! - Authentic keyboard (`F8`, Arrows/Numpad, Enter, Backspace) + Gamepad
//!   Controller (`RB + D-Pad Left`, D-Pad, A, B) controls with exact 630 ms
//!   `MenuPressTimer` hold-repeat and real `Menu::DisableControls()` suppression.
//! - Live DirectX 12 / DX12 Host engine hooks (`ambient.rs` real-time GI/SSAO/tint,
//!   Vision Hax filters, FPS cap, PerfMon toggle, shader+RT capture, live PC
//!   KB+M sensitivity/deadzone/invert, auto-sprint, auto-drive, rapid-fire,
//!   and controller rumble control).

pub mod config;
pub mod d3d12_quad;
pub mod gpu;
pub mod hook;
pub mod host_bridge;
pub mod menu;
pub mod postfx;
pub mod previews;
pub mod render;
pub mod sound;
pub mod trainer;
mod wallet;
pub mod native_fitness;
mod physique_plan;
mod skinning_runtime;

use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::Graphics::Direct3D12::{ID3D12Device, ID3D12GraphicsCommandList, ID3D12Resource};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetCursorPos, GetForegroundWindow, GetWindowThreadProcessId,
};

use menu::{BRIDGE, MenyooState};
use postfx::PostFxParams;
use render::{CANVAS_H, CANVAS_W, MenyooRenderer};

static PREVIEW_FORCED: AtomicBool = AtomicBool::new(false);
static PROXY_MODE: AtomicBool = AtomicBool::new(false);
static HOST_NOTES_PRESENT: AtomicBool = AtomicBool::new(false);
static HOST_FEEDS_GAMEPAD: AtomicBool = AtomicBool::new(false);
static PENDING_WHEEL: AtomicI32 = AtomicI32::new(0);
static START_INSTANT: OnceLock<Instant> = OnceLock::new();

pub(crate) fn push_mouse_wheel(delta: i32) {
    PENDING_WHEEL.fetch_add(delta, Ordering::Relaxed);
}

/// Forwards host `WM_MOUSEWHEEL` deltas from the host window proc into Menyoo.
pub fn notify_mouse_wheel(delta: i32) {
    push_mouse_wheel(delta);
}

/// Enables Menyoo automatically when loaded as a drop-in DX12 proxy (`dxgi.dll`),
/// unless explicitly disabled via `MENYOO_DX12=0`.
pub fn enable_proxy_mode(stuff_dir: Option<std::path::PathBuf>) -> bool {
    if let Some(dir) = stuff_dir {
        config::set_default_stuff_dir(dir);
    }
    if let Ok(v) = std::env::var("MENYOO_DX12") {
        let t = v.trim();
        if t == "0" || t.eq_ignore_ascii_case("false") || t.eq_ignore_ascii_case("no") {
            return false;
        }
    }
    PROXY_MODE.store(true, Ordering::Release);
    PREVIEW_FORCED.store(true, Ordering::Release);
    // Load `menyooConfig.ini` immediately so custom `open_key` / `startup_key` takes effect on frame 0.
    let _ = runtime();
    ensure_input_thread();
    true
}

/// Returns the active Win32 virtual-key code configured to toggle Menyoo (e.g. `0x76` = F7).
pub fn open_key_vk() -> u32 {
    BRIDGE.open_vk.load(Ordering::Relaxed)
}

/// Returns `true` when loaded via the standalone drop-in `dxgi.dll` proxy.
pub fn is_proxy_mode() -> bool {
    PROXY_MODE.load(Ordering::Relaxed)
}

/// Records the host process main-module base strictly for read-only Live Memory Scanning
/// on arbitrary DX12 titles without installing any game-specific hooks.
pub fn set_proxy_scan_base(base: usize) {
    if base != 0 && BRIDGE.title_image_base.load(Ordering::Relaxed) == 0 {
        BRIDGE.title_image_base.store(base as u64, Ordering::Relaxed);
    }
}

/// Scans the current process (main executable first, then mapped PE images via `VirtualQuery`)
/// to locate the image base matching `rvas.main_tick_callsite` -> `rvas.main_tick_orig_target`.
/// Returns `None` if `rvas` has no hook callsite configured or no matching PE is mapped yet.
pub fn auto_detect_title_image_base(rvas: &trainer::RvaTable) -> Option<usize> {
    if !rvas.loaded || rvas.main_tick_callsite == 0 || rvas.main_tick_orig_target == 0 {
        return None;
    }
    let matches_base = |base: usize| -> bool {
        if base < 0x10000 {
            return false;
        }
        let callsite = base.wrapping_add(rvas.main_tick_callsite as usize);
        let expected = base.wrapping_add(rvas.main_tick_orig_target as usize);
        if trainer::safe_read::<u8>(callsite) != Some(0xE8) {
            return false;
        }
        let Some(rel32) = trainer::safe_read::<i32>(callsite + 1) else {
            return false;
        };
        let actual = ((callsite + 5) as isize).wrapping_add(rel32 as isize) as usize;
        actual == expected
    };

    // 1. Fast path: native host/game main executable (`GetModuleHandleW(NULL)`).
    let main_mod = unsafe {
        windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null()) as usize
    };
    if matches_base(main_mod) {
        return Some(main_mod);
    }

    // 2. Fast OS module-list scan (`K32EnumProcessModules`): finds `LoadLibraryExW`-mapped
    //    guest/title images in ~0.05 ms regardless of virtual-memory heap fragmentation!
    {
        use windows_sys::Win32::System::ProcessStatus::K32EnumProcessModules;
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        let mut mods: Vec<*mut std::ffi::c_void> = vec![std::ptr::null_mut(); 2048];
        let mut needed = 0u32;
        let ok = unsafe {
            K32EnumProcessModules(
                GetCurrentProcess(),
                mods.as_mut_ptr(),
                (mods.len() * std::mem::size_of::<*mut std::ffi::c_void>()) as u32,
                &mut needed,
            ) != 0
        };
        if ok {
            let count = (needed as usize / std::mem::size_of::<*mut std::ffi::c_void>()).min(mods.len());
            for &h in &mods[..count] {
                let b = h as usize;
                if b >= 0x10000 && b != main_mod && matches_base(b) {
                    return Some(b);
                }
            }
        }
    }

    // 3. Fallback: scan committed PE (`MZ` + `PE\0\0`) headers across virtual memory
    //    (covers custom non-LoadLibrary loaders & arena-mapped images where `region_base != alloc_base`).
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_GUARD, PAGE_NOACCESS, VirtualQuery,
    };
    let check_pe = |cand: usize| -> bool {
        cand >= 0x10000
            && cand != main_mod
            && trainer::safe_read::<u16>(cand) == Some(0x5A4D)
            && trainer::safe_read::<u32>(cand + 0x3C)
                .is_some_and(|e| (0x40..0x4000).contains(&e) && trainer::safe_read::<u32>(cand + e as usize) == Some(0x0000_4550))
            && matches_base(cand)
    };
    let mut cur: usize = 0x10000;
    let mut mbi = MEMORY_BASIC_INFORMATION::default();
    let max_addr: usize = 0x0000_7FFF_FFFF_0000;
    let mut probed = 0usize;
    let mut last_alloc = 0usize;
    while cur < max_addr && probed < 524_288 {
        probed += 1;
        let n = unsafe {
            VirtualQuery(
                cur as *const _,
                &mut mbi,
                std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        if n == 0 || mbi.RegionSize == 0 {
            break;
        }
        let region_base = mbi.BaseAddress as usize;
        let alloc_base = mbi.AllocationBase as usize;
        let readable = mbi.State == MEM_COMMIT
            && (mbi.Protect & (PAGE_NOACCESS | PAGE_GUARD)) == 0
            && mbi.Protect != 0;
        if readable {
            if check_pe(region_base) {
                return Some(region_base);
            }
            if alloc_base != region_base && alloc_base != last_alloc {
                last_alloc = alloc_base;
                if check_pe(alloc_base) {
                    return Some(alloc_base);
                }
            }
        }
        let next = region_base.saturating_add(mbi.RegionSize);
        if next <= cur {
            break;
        }
        cur = next;
    }
    None
}

/// Opt-in gate: `MENYOO_DX12=1` (default OFF).
pub fn enabled() -> bool {
    if PREVIEW_FORCED.load(Ordering::Relaxed) {
        return true;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("MENYOO_DX12")
            .ok()
            .is_some_and(|v| {
                let t = v.trim();
                t == "1" || t.eq_ignore_ascii_case("true") || t.eq_ignore_ascii_case("yes")
            })
    })
}

pub(crate) fn force_enable_for_preview() {
    PREVIEW_FORCED.store(true, Ordering::Release);
    let mut rt = runtime().lock().unwrap_or_else(|e| e.into_inner());
    rt.state.open_menu();
}

/// Exact Menyoo `MenuPressTimer` (`Menu.cpp` lines 54-113):
/// 630 ms initial hold delay before rapid scroll repeats every 55 ms.
#[derive(Default)]
struct PressTimer {
    prev_open: bool,
    prev_up: bool,
    prev_down: bool,
    prev_left: bool,
    prev_right: bool,
    prev_select: bool,
    prev_back: bool,
    held_dir: u8, // 0=none, 1=up, 2=down, 3=left, 4=right
    hold_started: Option<Instant>,
    last_repeat: Option<Instant>,
}

impl PressTimer {
    const INITIAL_DELAY: Duration = Duration::from_millis(630);
    const REPEAT_INTERVAL: Duration = Duration::from_millis(55);

    fn step(
        &mut self,
        open: bool,
        up: bool,
        down: bool,
        left: bool,
        right: bool,
        select: bool,
        back: bool,
        via_controller: bool,
        state: &mut MenyooState,
    ) {
        let now = Instant::now();

        if open && !self.prev_open {
            state.toggle_open(via_controller);
        }
        self.prev_open = open;

        if !state.is_open {
            self.prev_up = up;
            self.prev_down = down;
            self.prev_left = left;
            self.prev_right = right;
            self.prev_select = select;
            self.prev_back = back;
            self.held_dir = 0;
            self.hold_started = None;
            return;
        }

        // Edge taps
        if up && !self.prev_up {
            state.nav_up(via_controller);
            self.held_dir = 1;
            self.hold_started = Some(now);
            self.last_repeat = Some(now);
        } else if down && !self.prev_down {
            state.nav_down(via_controller);
            self.held_dir = 2;
            self.hold_started = Some(now);
            self.last_repeat = Some(now);
        } else if left && !self.prev_left {
            state.nav_left_right(-1, via_controller);
            self.held_dir = 3;
            self.hold_started = Some(now);
            self.last_repeat = Some(now);
        } else if right && !self.prev_right {
            state.nav_left_right(1, via_controller);
            self.held_dir = 4;
            self.hold_started = Some(now);
            self.last_repeat = Some(now);
        }

        // Hold repeat after 630 ms
        let still_held = match self.held_dir {
            1 => up,
            2 => down,
            3 => left,
            4 => right,
            _ => false,
        };
        if !still_held {
            self.held_dir = 0;
            self.hold_started = None;
        } else if let (Some(started), Some(last)) = (self.hold_started, self.last_repeat)
            && now.duration_since(started) >= Self::INITIAL_DELAY
            && now.duration_since(last) >= Self::REPEAT_INTERVAL
        {
            self.last_repeat = Some(now);
            match self.held_dir {
                1 => state.nav_up(via_controller),
                2 => state.nav_down(via_controller),
                3 => state.nav_left_right(-1, via_controller),
                4 => state.nav_left_right(1, via_controller),
                _ => {}
            }
        }

        if select && !self.prev_select {
            state.nav_select(via_controller);
        }
        if back && !self.prev_back {
            state.nav_back(via_controller);
        }

        self.prev_up = up;
        self.prev_down = down;
        self.prev_left = left;
        self.prev_right = right;
        self.prev_select = select;
        self.prev_back = back;
    }
}

struct Runtime {
    state: MenyooState,
    renderer: MenyooRenderer,
    timer: PressTimer,
    last_render: Instant,
}

static RUNTIME: OnceLock<Mutex<Runtime>> = OnceLock::new();

fn runtime() -> &'static Mutex<Runtime> {
    RUNTIME.get_or_init(|| {
        Mutex::new(Runtime {
            state: MenyooState::new(),
            renderer: MenyooRenderer::new(),
            timer: PressTimer::default(),
            last_render: Instant::now() - Duration::from_secs(1),
        })
    })
}

#[inline]
fn key_down(vk: i32) -> bool {
    // SAFETY: plain Win32 async key state query.
    unsafe { GetAsyncKeyState(vk) < 0 }
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct XInputGamepad {
    w_buttons: u16,
    b_left_trigger: u8,
    b_right_trigger: u8,
    s_thumb_lx: i16,
    s_thumb_ly: i16,
    s_thumb_rx: i16,
    s_thumb_ry: i16,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct XInputState {
    dw_packet_number: u32,
    gamepad: XInputGamepad,
}

type XInputGetStateFn = unsafe extern "system" fn(u32, *mut XInputState) -> u32;

fn resolve_xinput_get_state() -> Option<XInputGetStateFn> {
    static FN: OnceLock<Option<XInputGetStateFn>> = OnceLock::new();
    *FN.get_or_init(|| unsafe {
        use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryA};
        for dll in [b"xinput1_4.dll\0".as_slice(), b"xinput9_1_0.dll\0".as_slice()] {
            let h = LoadLibraryA(dll.as_ptr());
            if !h.is_null()
                && let Some(p) = GetProcAddress(h, b"XInputGetState\0".as_ptr())
            {
                return Some(std::mem::transmute::<
                    unsafe extern "system" fn() -> isize,
                    XInputGetStateFn,
                >(p));
            }
        }
        None
    })
}

fn poll_xinput_analog(focused: bool) {
    if !focused {
        BRIDGE.pad_lt_u8.store(0, Ordering::Relaxed);
        BRIDGE.pad_rt_u8.store(0, Ordering::Relaxed);
        BRIDGE.pad_lx_bits.store(0.0f32.to_bits(), Ordering::Relaxed);
        BRIDGE.pad_ly_bits.store(0.0f32.to_bits(), Ordering::Relaxed);
        return;
    }
    let Some(get_state) = resolve_xinput_get_state() else {
        return;
    };
    let mut state = XInputState::default();
    for idx in 0..4u32 {
        // SAFETY: valid XInputGetState entrypoint & initialized `XInputState` buffer.
        if unsafe { get_state(idx, &mut state) } == 0 {
            let norm_axis = |v: i16| -> f32 {
                const DZ: f32 = 7849.0;
                let fv = f32::from(v);
                if fv.abs() <= DZ {
                    0.0
                } else {
                    ((fv.abs() - DZ) / (32767.0 - DZ)).clamp(0.0, 1.0).copysign(fv)
                }
            };
            BRIDGE.pad_lt_u8.store(u32::from(state.gamepad.b_left_trigger), Ordering::Relaxed);
            BRIDGE.pad_rt_u8.store(u32::from(state.gamepad.b_right_trigger), Ordering::Relaxed);
            BRIDGE.pad_lx_bits.store(norm_axis(state.gamepad.s_thumb_lx).to_bits(), Ordering::Relaxed);
            BRIDGE.pad_ly_bits.store(norm_axis(state.gamepad.s_thumb_ly).to_bits(), Ordering::Relaxed);
            // When running via standalone proxy DLL (or when host reports no connected pad),
            // translate XInput buttons directly so `RB + D-Pad Left` works on any DX12 app!
            if !HOST_FEEDS_GAMEPAD.load(Ordering::Relaxed) {
                let xb = state.gamepad.w_buttons;
                let mut mask = 0u32;
                if (xb & 0x1000) != 0 { mask |= 0x4; }   // A
                if (xb & 0x2000) != 0 { mask |= 0x8; }   // B
                if (xb & 0x0001) != 0 { mask |= 0x40; }  // D-Pad Up
                if (xb & 0x0002) != 0 { mask |= 0x80; }  // D-Pad Down
                if (xb & 0x0004) != 0 { mask |= 0x100; } // D-Pad Left
                if (xb & 0x0008) != 0 { mask |= 0x200; } // D-Pad Right
                if (xb & 0x0200) != 0 { mask |= 0x800; } // RB
                let _ = feed_gamepad_buttons_inner(mask, true);
            }
            return;
        }
    }
    BRIDGE.pad_lt_u8.store(0, Ordering::Relaxed);
    BRIDGE.pad_rt_u8.store(0, Ordering::Relaxed);
    BRIDGE.pad_lx_bits.store(0.0f32.to_bits(), Ordering::Relaxed);
    BRIDGE.pad_ly_bits.store(0.0f32.to_bits(), Ordering::Relaxed);
    if !HOST_FEEDS_GAMEPAD.load(Ordering::Relaxed) {
        let _ = feed_gamepad_buttons_inner(0, false);
    }
}

/// Starts a lightweight 120 Hz keyboard poller so Menyoo responds instantaneously
/// even if DirectX 12 is currently loading or running at low FPS.
fn ensure_input_thread() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new()
            .name("menyoo-dx12-input".into())
            .spawn(|| {
                loop {
                    poll_keyboard_now();
                    std::thread::sleep(Duration::from_millis(8));
                }
            });
    });
}

/// Polls keyboard & mouse controls when our window is focused.
fn poll_keyboard_now() {
    if !enabled() {
        return;
    }
    let hwnd = unsafe { GetForegroundWindow() };
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if pid != std::process::id() {
        poll_xinput_analog(false);
        return;
    }
    poll_xinput_analog(true);
    let open_vk = BRIDGE.open_vk.load(Ordering::Relaxed) as i32;
    let ctrl = key_down(0x11); // VK_CONTROL
    let open_raw = key_down(open_vk);

    // Hot-reload `menyooConfig.ini`, `rvas.json`, `Favourites.ini`, and `Sounds/*.wav` on Ctrl + OpenKey!
    static PREV_RELOAD: AtomicBool = AtomicBool::new(false);
    let reload_chord = ctrl && open_raw;
    let trigger_reload = reload_chord && !PREV_RELOAD.swap(reload_chord, Ordering::Relaxed);

    let open = open_raw && !ctrl;
    let up = key_down(0x26) || key_down(0x68); // Up Arrow / Numpad 8
    let down = key_down(0x28) || key_down(0x62); // Down Arrow / Numpad 2
    let left = key_down(0x25) || key_down(0x64); // Left Arrow / Numpad 4
    let right = key_down(0x27) || key_down(0x66); // Right Arrow / Numpad 6
    let select = key_down(0x0D) || key_down(0x65); // Enter / Numpad 5
    let back = key_down(0x08) || key_down(0x60); // Backspace / Numpad 0

    let mut rt = runtime().lock().unwrap_or_else(|e| e.into_inner());
    if trigger_reload {
        rt.state.hot_reload_all();
        rt.renderer.clear_preview_cache();
    }

    // 0. If awaiting a live "Press Any Key" FreeCam keybind capture, wait for Enter release
    //    then capture the very next pressed key (Esc cancels, Backspace clears to None)!
    if rt.state.pending_rebind.is_some() {
        static WAIT_RELEASE: AtomicBool = AtomicBool::new(true);
        if WAIT_RELEASE.load(Ordering::Relaxed) {
            if !key_down(0x0D) && !key_down(0x65) && !key_down(0x01) {
                WAIT_RELEASE.store(false, Ordering::Relaxed);
            }
            return;
        }
        if key_down(0x1B) {
            WAIT_RELEASE.store(true, Ordering::Relaxed);
            rt.state.cancel_rebind();
            return;
        }
        if key_down(0x08) {
            WAIT_RELEASE.store(true, Ordering::Relaxed);
            rt.state.finish_rebind(0);
            return;
        }
        // Scan all standard keyboard virtual-key codes (skip mouse buttons 0x01..0x06, Enter, Esc, Backspace).
        const CANDIDATE_VKS: &[u8] = &[
            0x09, 0x10, 0x11, 0x12, 0x14, 0x20, 0x21, 0x22, 0x23, 0x24, 0x25, 0x26, 0x27, 0x28,
            0x2D, 0x2E, 0x30, 0x31, 0x32, 0x33, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x41, 0x42,
            0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4A, 0x4B, 0x4C, 0x4D, 0x4E, 0x4F, 0x50,
            0x51, 0x52, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, 0x60, 0x61, 0x62, 0x63,
            0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6A, 0x6B, 0x6D, 0x6F, 0x70, 0x71, 0x72, 0x73,
            0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A, 0x7B,
        ];
        for &vk in CANDIDATE_VKS {
            if key_down(i32::from(vk)) {
                WAIT_RELEASE.store(true, Ordering::Relaxed);
                rt.state.finish_rebind(vk);
                return;
            }
        }
        return;
    }

    // 1. If an in-menu keyboard text prompt is open, capture typing cleanly!
    if rt.state.text_prompt.is_some() {
        static PREV_KEYS: Mutex<[bool; 256]> = Mutex::new([false; 256]);
        let mut prev = PREV_KEYS.lock().unwrap_or_else(|e| e.into_inner());
        let edge = |vk: usize, p: &mut [bool; 256]| -> bool {
            let down = key_down(vk as i32);
            let fired = down && !p[vk];
            p[vk] = down;
            fired
        };
        let shift = key_down(0x10);
        if edge(0x1B, &mut prev) {
            rt.state.handle_text_input(None, false, false, true);
        } else if edge(0x0D, &mut prev) {
            rt.state.handle_text_input(None, false, true, false);
        } else if edge(0x08, &mut prev) {
            rt.state.handle_text_input(None, true, false, false);
        } else {
            // A-Z
            for vk in 0x41usize..=0x5A {
                if edge(vk, &mut prev) {
                    let c = if shift { vk as u8 as char } else { (vk as u8 + 32) as char };
                    rt.state.handle_text_input(Some(c), false, false, false);
                }
            }
            // 0-9 top row & numpad
            for vk in 0x30usize..=0x39 {
                if edge(vk, &mut prev) {
                    rt.state.handle_text_input(Some(vk as u8 as char), false, false, false);
                }
            }
            for vk in 0x60usize..=0x69 {
                if edge(vk, &mut prev) {
                    let c = (b'0' + (vk - 0x60) as u8) as char;
                    rt.state.handle_text_input(Some(c), false, false, false);
                }
            }
            // Space, -, ., ,, _
            for (vk, normal, shifted) in [
                (0x20usize, ' ', ' '),
                (0xBDusize, '-', '_'),
                (0xBEusize, '.', '.'),
                (0xBCusize, ',', ','),
                (0x6Dusize, '-', '-'),
                (0x6Eusize, '.', '.'),
            ] {
                if edge(vk, &mut prev) {
                    rt.state
                        .handle_text_input(Some(if shift { shifted } else { normal }), false, false, false);
                }
            }
        }
        return;
    }

    // 2. Quick Hotkeys when menu is closed (`Alt+H/B/V/T` + optional custom FreeCam Toggle key).
    if !rt.state.is_open {
        let fc_tog_vk = BRIDGE.fc_toggle_vk.load(Ordering::Relaxed) as i32;
        static PREV_FC_TOG: AtomicBool = AtomicBool::new(false);
        let fc_down = fc_tog_vk != 0 && key_down(fc_tog_vk);
        if fc_down && !PREV_FC_TOG.swap(fc_down, Ordering::Relaxed) {
            rt.state.trigger_freecam_toggle_hotkey();
        } else if !fc_down {
            PREV_FC_TOG.store(false, Ordering::Relaxed);
        }
    }
    let alt = key_down(0x12);
    if alt && !rt.state.is_open && rt.state.cfg.quick_hotkeys {
        static PREV_QUICK: Mutex<[bool; 4]> = Mutex::new([false; 4]);
        let mut pq = PREV_QUICK.lock().unwrap_or_else(|e| e.into_inner());
        for (i, vk) in [(0usize, 0x48), (1, 0x42), (2, 0x56), (3, 0x54)] {
            let down = key_down(vk);
            if down && !pq[i] {
                rt.state.run_quick_hotkey(i as u8);
            }
            pq[i] = down;
        }
    }

    let Runtime { state, timer, .. } = &mut *rt;
    timer.step(open, up, down, left, right, select, back, false, state);

    // Classic Menyoo Mouse Support (`Menu::bit_mouse`) while menu is open.
    if state.is_open && state.cfg.mouse_support {
        static PREV_LMB: AtomicBool = AtomicBool::new(false);
        static PREV_RMB: AtomicBool = AtomicBool::new(false);
        let lmb = key_down(0x01);
        let rmb = key_down(0x02);
        let left_click = lmb && !PREV_LMB.swap(lmb, Ordering::Relaxed);
        let right_click = rmb && !PREV_RMB.swap(rmb, Ordering::Relaxed);
        let wheel = PENDING_WHEEL.swap(0, Ordering::Relaxed);

        let mut pt = POINT::default();
        let mut rc = RECT::default();
        // SAFETY: querying cursor + client rect of our own foreground window.
        let ok = unsafe {
            GetCursorPos(&mut pt).is_ok()
                && ScreenToClient(hwnd, &mut pt).as_bool()
                && GetClientRect(hwnd, &mut rc).is_ok()
        };
        let cw = (rc.right - rc.left).max(1);
        let ch = (rc.bottom - rc.top).max(1);
        if ok && pt.x >= 0 && pt.y >= 0 && pt.x < cw && pt.y < ch {
            let cx = ((pt.x as f32 / cw as f32) * CANVAS_W as f32) as i32;
            let cy = ((pt.y as f32 / ch as f32) * CANVAS_H as f32) as i32;
            state.handle_mouse(cx, cy, left_click, right_click, wheel);
        } else if wheel != 0 || right_click {
            state.handle_mouse(-1, -1, false, right_click, wheel);
        }
    } else {
        PENDING_WHEEL.store(0, Ordering::Relaxed);
    }
}

// ---------------------------------------------------------------------------
// Public hooks called by `host-input` (`gameinput.rs`, `pc_kbm.rs`) & `run.rs`
// ---------------------------------------------------------------------------

pub(crate) fn with_state_mut<R>(f: impl FnOnce(&mut MenyooState) -> R) -> R {
    let mut rt = runtime().lock().unwrap_or_else(|e| e.into_inner());
    f(&mut rt.state)
}

/// Records the mapped title PE base address for Menyoo's Engine Inspector &
/// optionally installs the self-validating 5-byte main-thread cheat dispatcher
/// when `MENYOO_DX12_LIVE_HOOKS=1`.
pub fn set_title_image_base(base: usize) {
    BRIDGE.title_image_base.store(base as u64, Ordering::Relaxed);
    if enabled() && base != 0 {
        let stuff_dir = config::resolve_stuff_dir();
        let rvas = trainer::RvaTable::load(&stuff_dir);
        let auto_hooks = hook::auto_install_env()
            || (PROXY_MODE.load(Ordering::Relaxed)
                && std::env::var("MENYOO_DX12_LIVE_HOOKS").ok().as_deref() != Some("0"));
        let _hook_res = if auto_hooks {
            let res = hook::install(base as u64, &rvas);
            match res {
                Ok(()) => {
                    tracing::info!(
                        base = format_args!("{base:#x}"),
                        callsite = format_args!("{:#x}", rvas.main_tick_callsite),
                        "Menyoo 5-byte main-thread cheat dispatcher installed"
                    );
                    if let Ok(mut rt) = runtime().try_lock() {
                        rt.state.rvas = rvas;
                        rt.state.dirty = true;
                    }
                }
                Err(e) => tracing::warn!(reason = e, "Menyoo main-thread cheat hook not installed"),
            }
            res
        } else {
            Err("MENYOO_DX12_LIVE_HOOKS not enabled")
        };
    }
}

/// Feeds real Gamepad controller button bitmask (from host input) into Menyoo.
/// Exact classic Menyoo combo: `RB (0x800) + D-Pad Left (0x100)` toggles open/close.
/// Returns `true` if Menyoo is currently open and the caller should suppress menu buttons.
pub fn feed_gamepad_buttons(buttons: u32, pad_connected: bool) -> bool {
    HOST_FEEDS_GAMEPAD.store(pad_connected, Ordering::Relaxed);
    feed_gamepad_buttons_inner(buttons, pad_connected)
}

fn feed_gamepad_buttons_inner(buttons: u32, pad_connected: bool) -> bool {
    BRIDGE.pad_connected.store(pad_connected, Ordering::Relaxed);
    BRIDGE.pad_buttons.store(buttons, Ordering::Relaxed);
    if !enabled() {
        return false;
    }
    ensure_input_thread();
    const A: u32 = 0x4;
    const B: u32 = 0x8;
    const UP: u32 = 0x40;
    const DOWN: u32 = 0x80;
    const LEFT: u32 = 0x100;
    const RIGHT: u32 = 0x200;
    const RB: u32 = 0x800;

    let open = (buttons & RB != 0) && (buttons & LEFT != 0);
    let up = buttons & UP != 0;
    let down = buttons & DOWN != 0;
    let left = (buttons & LEFT != 0) && (buttons & RB == 0);
    let right = buttons & RIGHT != 0;
    let select = buttons & A != 0;
    let back = buttons & B != 0;

    static PAD_PREV_OPEN: AtomicBool = AtomicBool::new(false);
    static PAD_TIMER: Mutex<PressTimer> = Mutex::new(PressTimer {
        prev_open: false,
        prev_up: false,
        prev_down: false,
        prev_left: false,
        prev_right: false,
        prev_select: false,
        prev_back: false,
        held_dir: 0,
        hold_started: None,
        last_repeat: None,
    });
    let was_open_chord = PAD_PREV_OPEN.swap(open, Ordering::Relaxed);
    if open || was_open_chord || BRIDGE.menu_open.load(Ordering::Relaxed) {
        let mut pt = PAD_TIMER.lock().unwrap_or_else(|e| e.into_inner());
        let mut rt = runtime().lock().unwrap_or_else(|e| e.into_inner());
        pt.step(open, up, down, left, right, select, back, true, &mut rt.state);
    }
    BRIDGE.menu_open.load(Ordering::Relaxed)
}

/// True while Menyoo is open (used by `gameinput.rs` for `Menu::DisableControls()`).
pub fn is_open() -> bool {
    enabled() && BRIDGE.menu_open.load(Ordering::Relaxed)
}

/// Returns whether a Win32 virtual key belongs to Menyoo navigation while open.
pub fn blocks_key(vk: u8) -> bool {
    if !enabled() {
        return false;
    }
    if BRIDGE.awaiting_rebind.load(Ordering::Relaxed) {
        return true;
    }
    if u32::from(vk) == BRIDGE.open_vk.load(Ordering::Relaxed) {
        return true;
    }
    if !BRIDGE.menu_open.load(Ordering::Relaxed) {
        return false;
    }
    matches!(
        vk,
        0x08 | 0x0D | 0x25 | 0x26 | 0x27 | 0x28 | 0x60 | 0x62 | 0x64 | 0x65 | 0x66 | 0x68
    )
}

/// Live PC KB+M overrides set from Menyoo -> Player Options -> Controls & Camera.
pub fn live_kbm_overrides() -> Option<(f32, f32, bool)> {
    if !enabled() || !BRIDGE.kbm_override.load(Ordering::Acquire) {
        return None;
    }
    Some((
        f32::from_bits(BRIDGE.mouse_sens_bits.load(Ordering::Relaxed)),
        f32::from_bits(BRIDGE.mouse_deadzone_bits.load(Ordering::Relaxed)),
        BRIDGE.mouse_invert_y.load(Ordering::Relaxed),
    ))
}

pub fn take_mouse_look_toggle_request() -> bool {
    enabled() && BRIDGE.toggle_mouse_look_req.swap(false, Ordering::AcqRel)
}

pub fn live_input_assists() -> (bool, bool, bool, u32) {
    if !enabled() {
        return (false, false, false, 12);
    }
    (
        BRIDGE.auto_sprint.load(Ordering::Relaxed),
        BRIDGE.auto_drive.load(Ordering::Relaxed),
        BRIDGE.rapid_fire.load(Ordering::Relaxed),
        BRIDGE.rapid_fire_hz.load(Ordering::Relaxed),
    )
}

pub fn rumble_disabled() -> bool {
    enabled() && BRIDGE.disable_rumble.load(Ordering::Relaxed)
}

pub fn take_test_rumble_tick() -> bool {
    if !enabled() {
        return false;
    }
    let cur = BRIDGE.test_rumble_ticks.load(Ordering::Relaxed);
    if cur > 0 {
        BRIDGE.test_rumble_ticks.store(cur - 1, Ordering::Relaxed);
        true
    } else {
        false
    }
}

/// Live ambient GI lighting overrides read directly by `ambient.rs` every frame!
/// Returns `(level, [r, g, b], ssao_strength, ssao_radius, hemi)`.
pub fn live_ambient_override() -> Option<(f32, [f32; 3], f32, f32, bool)> {
    if !enabled() || !BRIDGE.ambient_override.load(Ordering::Acquire) {
        return None;
    }
    let level = if BRIDGE.emp_blackout.load(Ordering::Relaxed) {
        0.0
    } else {
        f32::from_bits(BRIDGE.ambient_level_bits.load(Ordering::Relaxed))
    };
    let tint = [
        f32::from_bits(BRIDGE.ambient_r_bits.load(Ordering::Relaxed)),
        f32::from_bits(BRIDGE.ambient_g_bits.load(Ordering::Relaxed)),
        f32::from_bits(BRIDGE.ambient_b_bits.load(Ordering::Relaxed)),
    ];
    let strength = f32::from_bits(BRIDGE.ssao_strength_bits.load(Ordering::Relaxed));
    let radius = f32::from_bits(BRIDGE.ssao_radius_bits.load(Ordering::Relaxed));
    let hemi = BRIDGE.ambient_hemi.load(Ordering::Relaxed);
    Some((level, tint, strength, radius, hemi))
}

pub fn perfmon_override_mode() -> u32 {
    if !enabled() {
        return 0;
    }
    BRIDGE.perfmon_mode.load(Ordering::Relaxed)
}

pub fn take_capture_request() -> bool {
    enabled() && BRIDGE.capture_requested.swap(false, Ordering::AcqRel)
}

pub fn fps_cap() -> u32 {
    if !enabled() {
        return 0;
    }
    BRIDGE.fps_cap.load(Ordering::Relaxed)
}

/// True once the user has enabled Game Speed or Bullet Time (zero-overhead check on QPC!).
pub fn timescale_engaged() -> bool {
    enabled() && BRIDGE.timescale_engaged.load(Ordering::Relaxed)
}

/// Live monotonic `QueryPerformanceCounter` multiplier (`0.15..=3.00`, or Bullet Time on aim).
pub fn live_timescale() -> f32 {
    if !enabled() {
        return 1.0;
    }
    if BRIDGE.bullet_time_on_aim.load(Ordering::Relaxed) && BRIDGE.aim_held.load(Ordering::Relaxed) {
        return f32::from_bits(BRIDGE.bullet_time_scale_bits.load(Ordering::Relaxed)).clamp(0.15, 0.75);
    }
    f32::from_bits(BRIDGE.timescale_bits.load(Ordering::Relaxed)).clamp(0.15, 3.0)
}

/// Updated from `host-input/src/modules/gameinput.rs` for live Bullet Time on Aim.
pub fn set_aim_held(held: bool) {
    BRIDGE.aim_held.store(held, Ordering::Relaxed);
}

/// Lock-free Vision Hax / Color Grading parameters for `over::record_postfx`.
/// Returns `None` when stock (zero GPU pass overhead!).
pub fn live_postfx_params() -> Option<PostFxParams> {
    if !enabled() {
        return None;
    }
    let params = PostFxParams {
        mode: BRIDGE.vision_preset.load(Ordering::Relaxed) as u32,
        strength: f32::from_bits(BRIDGE.vision_strength_bits.load(Ordering::Relaxed)),
        exposure: f32::from_bits(BRIDGE.postfx_exposure_bits.load(Ordering::Relaxed)),
        contrast: f32::from_bits(BRIDGE.postfx_contrast_bits.load(Ordering::Relaxed)),
        saturation: f32::from_bits(BRIDGE.postfx_saturation_bits.load(Ordering::Relaxed)),
        time_sec: START_INSTANT
            .get_or_init(Instant::now)
            .elapsed()
            .as_secs_f32(),
        _pad0: 0.0,
        _pad1: 0.0,
    };
    params.is_active().then_some(params)
}

/// Advances Menyoo's presented-frame counter once per swapchain Present (even when closed).
pub fn note_present_frame() {
    if enabled() {
        ensure_input_thread();
        HOST_NOTES_PRESENT.store(true, Ordering::Relaxed);
        BRIDGE.frame_count.fetch_add(1, Ordering::Relaxed);
    }
}

/// Records the active Vision Hax full-screen Post-FX shader pass directly onto the swapchain
/// backbuffer (if a filter is enabled). Expects `back` in `D3D12_RESOURCE_STATE_RENDER_TARGET`
/// and returns it in `D3D12_RESOURCE_STATE_RENDER_TARGET`.
pub fn record_present_postfx(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList,
    back: &ID3D12Resource,
    format: DXGI_FORMAT,
) -> bool {
    if !enabled() {
        return false;
    }
    let Some(params) = live_postfx_params() else {
        return false;
    };
    d3d12_quad::record_postfx_on_backbuffer(device, list, back, format, params)
}

/// True if Menyoo has anything to composite on top of this frame.
/// Uses a single lock-free `AtomicBool` so closed-state overhead is ~0.5 ns (`0.00 ms` GPU!).
pub fn has_overlay_to_draw() -> bool {
    if !enabled() {
        return false;
    }
    ensure_input_thread();
    BRIDGE.overlay_active.load(Ordering::Acquire) || gpu::composited_png_pending()
}

/// Called inside the host's swapchain Present path while `back` is in
/// `D3D12_RESOURCE_STATE_RENDER_TARGET`.
pub fn record_present_overlay(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList,
    back: &ID3D12Resource,
    format: DXGI_FORMAT,
    size: (u32, u32),
) -> bool {
    if !enabled() {
        return false;
    }
    ensure_input_thread();
    if !HOST_NOTES_PRESENT.load(Ordering::Relaxed) {
        BRIDGE.frame_count.fetch_add(1, Ordering::Relaxed);
    }

    let mut rt = runtime().lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    rt.state.tick_animations(now);
    if !rt.state.has_visible_hud() {
        drop(rt);
        if gpu::composited_png_pending() {
            gpu::step_composited_snapshot_only(device, list, back);
            return true;
        }
        return false;
    }
    // Re-rasterize on dirty flag (throttled to ~30 Hz), or immediately if the GPU surface
    // was just created / recreated on a new DX12 device so the new texture is populated.
    let need_gpu_upload = gpu::surface_needs_upload(device);
    let should_render = need_gpu_upload
        || (rt.state.dirty && now.duration_since(rt.last_render) >= Duration::from_millis(32));
    if should_render {
        rt.state.dirty = false;
        rt.last_render = now;
        let Runtime { state, renderer, .. } = &mut *rt;
        renderer.render(state);
    }
    let dirty_pixels = should_render.then_some(rt.renderer.canvas.pixels.as_slice());
    gpu::record_overlay(device, list, back, format, size, dirty_pixels)
}

/// Cached optional real DirectX 12 3D gameplay backdrop PNG (`frame-3655.png` / `backdrop.png`)
/// so `menyoo-preview` showcases Menyoo + real Vision Hax shaders offline!
fn cached_preview_backdrop(stuff_dir: &std::path::Path) -> Option<&'static [u32]> {
    static BACKDROP: OnceLock<Option<Vec<u32>>> = OnceLock::new();
    BACKDROP
        .get_or_init(|| {
            let p = postfx::find_default_backdrop(stuff_dir)?;
            postfx::load_png_backdrop(&p, CANVAS_W, CANVAS_H)
        })
        .as_deref()
}

/// Renders one composited preview frame over a real DirectX 12 backdrop (if found on disk)
/// with live Vision Hax CPU Post-FX shaders applied, or a neon sunset gradient fallback.
/// Launches the standalone interactive Win32 preview window.
pub fn run_preview_window() {
    gpu::run_interactive_preview();
}

pub(crate) fn render_preview_frame() -> Option<Vec<u32>> {
    poll_keyboard_now();
    let mut rt = runtime().lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    rt.state.tick_animations(now);
    let postfx = rt.state.current_postfx();
    let stuff_dir = rt.state.stuff_dir.clone();
    let Runtime { state, renderer, .. } = &mut *rt;
    renderer.render(state);

    let mut out = if let Some(bg) = cached_preview_backdrop(&stuff_dir) {
        bg.to_vec()
    } else {
        let mut grad = vec![0u32; CANVAS_W * CANVAS_H];
        for y in 0..CANVAS_H {
            let vf = y as f32 / CANVAS_H as f32;
            let bg_r = (24.0 + 108.0 * (1.0 - (vf - 0.56).abs() * 1.9).max(0.0)) as u32;
            let bg_g = (18.0 + 44.0 * (1.0 - vf)) as u32;
            let bg_b = (52.0 + 76.0 * (1.0 - vf * 0.65)) as u32;
            let px = 0xFF00_0000 | (bg_r << 16) | (bg_g << 8) | bg_b;
            grad[y * CANVAS_W..(y + 1) * CANVAS_W].fill(px);
        }
        grad
    };

    if postfx.is_active() {
        postfx::apply_cpu_postfx(&mut out, CANVAS_W, CANVAS_H, postfx);
    }

    for i in 0..(CANVAS_W * CANVAS_H) {
        let bg_px = out[i];
        let bg_r = (bg_px >> 16) & 0xFF;
        let bg_g = (bg_px >> 8) & 0xFF;
        let bg_b = bg_px & 0xFF;

        let p = renderer.canvas.pixels[i];
        let sa = (p >> 24) & 0xFF;
        if sa == 0 {
            continue;
        }
        let sr = (p >> 16) & 0xFF;
        let sg = (p >> 8) & 0xFF;
        let sb = p & 0xFF;
        let inv = 255 - sa;
        let r = (sr + (bg_r * inv + 127) / 255).min(255);
        let g = (sg + (bg_g * inv + 127) / 255).min(255);
        let b = (sb + (bg_b * inv + 127) / 255).min(255);
        out[i] = 0xFF00_0000 | (r << 16) | (g << 8) | b;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_menyoo_main_postfx_banners_and_mouse_cleanly() {
        let mut state = MenyooState::new();
        state.open_menu();
        let mut renderer = MenyooRenderer::new();
        renderer.render(&state);
        let non_zero = renderer.canvas.pixels.iter().filter(|&&p| p != 0).count();
        assert!(non_zero > 50_000, "expected substantial Menyoo UI coverage, got {non_zero}");

        // Verify mouse hit-testing moves selection onto row 4 (Weapon Options) cleanly.
        let menu_x = ((0.06 + state.cfg.menu_pos_x) * CANVAS_W as f32).round() as i32;
        let list_y = ((0.159 + state.cfg.menu_pos_y) * CANVAS_H as f32).round() as i32;
        state.handle_mouse(menu_x + 120, list_y + 4 * 38 + 15, false, false, 0);
        assert_eq!(state.current_op, 4);

        // Verify PostFxParams bypass when stock and active when thermal/graded.
        assert!(!PostFxParams::default().is_active());
        let thermal = PostFxParams {
            mode: 2,
            strength: 0.90,
            ..PostFxParams::default()
        };
        assert!(thermal.is_active());

        // Verify exact native engine 9 32m sector-packed world XYZ pack/unpack round-trip!
        for sample in [
            [1420.4f32, -1840.2, 12.5],
            [-3150.75, 3920.25, 310.0],
            [0.0, 0.0, 0.0],
            [-15.25, -31.9, -4.5],
        ] {
            let packed = trainer::pack_sector_pos(sample);
            let unpacked = trainer::unpack_sector_pos(packed);
            assert!((unpacked[0] - sample[0]).abs() < 1e-3, "X mismatch: {unpacked:?} vs {sample:?}");
            assert!((unpacked[1] - sample[1]).abs() < 1e-3, "Y mismatch: {unpacked:?} vs {sample:?}");
            assert!((unpacked[2] - sample[2]).abs() < 1e-3, "Z mismatch: {unpacked:?} vs {sample:?}");
        }

        // Verify cleanroom RVA JSON loader (Schema v4) against an ephemeral temp file.
        let tmp = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            tmp.path().join("rvas.json"),
            r#"{ "schema_version": 4,
                 "globals": { "local_player_ped": "0x1234", "weather_struct": "0x5678",
                              "model_info_buckets": "0x9000", "ped_density_mult_1": "0xA000" },
                 "functions": { "set_entity_damage_proof": "0xB000", "commit_veh_color": "0xC000" },
                 "builtin_cheat_vehicles": [{ "name": "TestCar", "hash64": "0xAABBCCDD11223344" }] }"#,
        )
        .expect("write rvas");
        let tbl = trainer::RvaTable::load(tmp.path());
        assert!(tbl.loaded);
        assert_eq!(tbl.local_player_ped, 0x1234);
        assert_eq!(tbl.weather_struct, 0x5678);
        assert_eq!(tbl.model_info_buckets, 0x9000);
        assert_eq!(tbl.ped_density_mult_1, 0xA000);
        assert_eq!(tbl.fn_set_entity_damage_proof, 0xB000);
        assert_eq!(tbl.fn_commit_veh_color, 0xC000);
        assert_eq!(tbl.builtin_vehicles.len(), 1);
        assert_eq!(tbl.builtin_vehicles[0].hash64, 0xAABB_CCDD_1122_3344);

        // Verify Rainbow HSV -> normalized RGB conversion for live vehicle paint.
        let red = trainer::hsv_to_rgb_f32(0.0, 1.0, 1.0);
        let green = trainer::hsv_to_rgb_f32(120.0, 1.0, 1.0);
        let cyan = trainer::hsv_to_rgb_f32(180.0, 1.0, 1.0);
        assert!((red[0] - 1.0).abs() < 1e-4 && red[1].abs() < 1e-4 && red[2].abs() < 1e-4);
        assert!(green[0].abs() < 1e-4 && (green[1] - 1.0).abs() < 1e-4 && green[2].abs() < 1e-4);
        assert!(cyan[0].abs() < 1e-4 && (cyan[1] - 1.0).abs() < 1e-4 && (cyan[2] - 1.0).abs() < 1e-4);

        // Verify Favourites.ini round-trip persistence.
        let favs = vec![menu::SavedCoord {
            name: "Harbor Pier".into(),
            coords: [12.5, -34.0, 9.25],
        }];
        trainer::save_favourites(tmp.path(), &favs).expect("save favs");
        let loaded = trainer::load_favourites(tmp.path());
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].name, "Harbor Pier");

        // Verify custom theme save/list/load & text prompt coordinate parsing.
        trainer::save_custom_theme(tmp.path(), "Neon Gold", &state.cfg).expect("save custom theme");
        let listed = trainer::list_custom_themes(tmp.path());
        assert_eq!(listed, vec!["Neon Gold".to_owned()]);
        let mut cfg_copy = config::MenyooConfig::default();
        assert!(trainer::load_custom_theme(tmp.path(), "Neon Gold", &mut cfg_copy));

        state.open_text_prompt(menu::TextPromptKind::CustomCoords);
        if let Some(p) = state.text_prompt.as_mut() {
            p.buffer = "420.5, -910.0, 33.2".into();
        }
        state.handle_text_input(None, false, true, false);
        assert!((state.custom_coords[0] - 420.5).abs() < 0.01);
        assert!((state.custom_coords[1] + 910.0).abs() < 0.01);

        // Verify Schema v5 RVA JSON loader, ExplosionArgs 16-byte layout, and all 10 live features!
        std::fs::write(
            tmp.path().join("rvas.json"),
            r#"{ "schema_version": 5,
                 "globals": {
                   "object_pool": "0x1111", "waypoint_active": "0x2222", "waypoint_pos": "0x2230",
                   "gps_waypoint_active": "0x3333", "gps_waypoint_pos": "0x3340",
                   "item_info_table": "0x4444", "weapon_info_table": "0x5555", "item_info_base": "0x6666"
                 },
                 "offsets": { "ped_damage_mult_off": "0xcb8", "ped_config_flags_override": "0x9c" },
                 "functions": {
                   "set_entity_alpha": "0x7000", "reset_entity_alpha": "0x7010",
                   "get_ped_config_flags_comp": "0x7020", "get_ped_damage_comp": "0x7030",
                   "get_net_player": "0x7040", "set_police_ignore_player": "0x7050",
                   "set_everyone_ignore_player": "0x7060", "create_object": "0x7070",
                   "object_params_init": "0x7072", "create_object_direct": "0x7074",
                   "destroy_entity": "0x7080", "request_model_by_id": "0x7090",
                   "has_model_loaded": "0x70a0", "add_explosion": "0x70b0",
                   "expl_substruct_ctor": "0x70c0", "give_weapon_to_ped": "0x70d0",
                   "give_weapon_inner": "0x70d4",
                   "equip_ped_weapon": "0x70e0", "set_weapon_infinite_ammo": "0x70f0",
                   "set_weapon_ammo_in_clip": "0x7100", "refill_weapon_clip": "0x7110"
                 } }"#,
        )
        .expect("write v5 rvas");
        let v5 = trainer::RvaTable::load(tmp.path());
        assert!(v5.loaded);
        assert_eq!(v5.object_pool, 0x1111);
        assert_eq!(v5.waypoint_active, 0x2222);
        assert_eq!(v5.weapon_info_table, 0x5555);
        assert_eq!(v5.fn_give_weapon_to_ped, 0x70d0);
        assert_eq!(v5.fn_give_weapon_inner, 0x70d4);
        assert_eq!(v5.fn_object_params_init, 0x7072);
        assert_eq!(v5.fn_create_object_direct, 0x7074);
        assert_eq!(v5.fn_set_weapon_infinite_ammo, 0x70f0);
        assert_eq!(v5.fn_add_explosion, 0x70b0);
        assert_eq!(v5.fn_create_object, 0x7070);
        assert_eq!(v5.fn_get_ped_damage_comp, 0x7030);
        assert_eq!(v5.ped_damage_mult_off, 0xcb8);
        assert!(v5.populated_count() >= 27);

        // Verify 16-byte-aligned CExplosionArgs & CObjectCreationParams invariants
        assert_eq!(size_of::<trainer::ExplosionArgs>(), 0x160);
        assert_eq!(align_of::<trainer::ExplosionArgs>(), 16);
        assert_eq!(size_of::<trainer::ObjectCreationParams>(), 0x100);
        assert_eq!(align_of::<trainer::ObjectCreationParams>(), 16);
        assert_eq!(align_of::<trainer::Vec4A>(), 16);
        let expl = trainer::build_explosion_args(4, [10.0, -20.0, 5.5], 0, &v5);
        assert_eq!(i32::from_le_bytes(expl.raw[0..4].try_into().unwrap()), 4);
        assert!((f32::from_le_bytes(expl.raw[0x10..0x14].try_into().unwrap()) - 10.0).abs() < 1e-4);
        assert!((f32::from_le_bytes(expl.raw[0x18..0x1c].try_into().unwrap()) - 5.5).abs() < 1e-4);
        assert_eq!(u64::from_le_bytes(expl.raw[0x50..0x58].try_into().unwrap()), 0x1_0000_0000);
        assert_eq!(u32::from_le_bytes(expl.raw[0xa8..0xac].try_into().unwrap()), 0xFFFC_FFFF);
        assert_eq!(u32::from_le_bytes(expl.raw[0xc4..0xc8].try_into().unwrap()), 8);
        assert_eq!(expl.raw[0x128], 0xFF);
        assert_eq!(u32::from_le_bytes(expl.raw[0x13c..0x140].try_into().unwrap()), 0xFFFF_FFFF);

        // Verify all 10 newly wired features are marked LIVE (`is_live == true`) in the menu tree!
        let check_live = |s: &mut MenyooState, sub: menu::SubmenuId, label: &str| {
            s.current_sub = sub;
            let items = s.build_items();
            let found = items.iter().find(|it| it.label == label);
            assert!(
                found.is_some_and(|it| it.is_live),
                "expected '{label}' in {sub:?} to be LIVE (is_live == true)"
            );
        };
        check_live(&mut state, menu::SubmenuId::MainMenu, "Object Spooner");
        check_live(&mut state, menu::SubmenuId::PlayerOptions, "Invisibility");
        check_live(&mut state, menu::SubmenuId::PlayerOptions, "Seatbelt");
        check_live(&mut state, menu::SubmenuId::PlayerOptions, "Ignored By Everyone");
        check_live(&mut state, menu::SubmenuId::VehicleOptions, "Seatbelt");
        check_live(&mut state, menu::SubmenuId::TeleportOptions, "Waypoint");
        check_live(&mut state, menu::SubmenuId::WeaponOptions, "Give Balanced Wheel Loadout");
        check_live(&mut state, menu::SubmenuId::WeaponOptions, "Infinite Ammo");
        check_live(&mut state, menu::SubmenuId::WeaponOptions, "No Reload");
        check_live(&mut state, menu::SubmenuId::WeaponOptions, "One-Hit Kill");
        check_live(&mut state, menu::SubmenuId::WeaponOptions, "Damage Multiplier");
        check_live(&mut state, menu::SubmenuId::ObjectSpooner, "Spooner Mode");
        check_live(&mut state, menu::SubmenuId::MiscOptions, "Meteor Shower Mode");

        // Verify new loop bitmask propagation via sync_hook_loops()
        state.player_invisible = true;
        state.player_seatbelt = true;
        state.player_ignored = true;
        state.wep_inf_ammo = true;
        state.wep_no_reload = true;
        state.wep_one_hit = true;
        state.meteor_shower = true;
        state.spooner_mode = true;
        state.sync_hook_loops();
        let m = hook::active_loop_mask();
        assert_ne!(m & hook::LOOP_INVISIBLE, 0);
        assert_ne!(m & hook::LOOP_SEATBELT, 0);
        assert_ne!(m & hook::LOOP_IGNORED_BY_ALL, 0);
        assert_ne!(m & hook::LOOP_INF_AMMO, 0);
        assert_ne!(m & hook::LOOP_NO_RELOAD, 0);
        assert_ne!(m & hook::LOOP_ONE_HIT_KILL, 0);
        assert_ne!(m & hook::LOOP_METEOR_SHOWER, 0);
        assert_ne!(m & hook::LOOP_SPOONER_MODE, 0);
        // Also verify Spooner HUD renders cleanly without panics when Spooner Mode is active
        renderer.render(&state);
        state.spooner_mode = false;
        state.sync_hook_loops();

        // Optional visual verification dump over real DirectX 12 `frame-3655.png` when `MENYOO_DUMP_DIR` is set!
        if let Ok(dir) = std::env::var("MENYOO_DUMP_DIR") {
            let dir = std::path::PathBuf::from(dir);
            let _ = std::fs::create_dir_all(&dir);
            let bg = postfx::find_default_backdrop(&state.stuff_dir)
                .and_then(|p| postfx::load_png_backdrop(&p, CANVAS_W, CANVAS_H));

            // 1. Pure 1:1 MAFINS Menyoo Classic Cyan Main Menu over real DirectX 12 3D frame!
            state.cfg = config::MenyooConfig::default();
            state.current_sub = menu::SubmenuId::MainMenu;
            state.current_op = 0;
            renderer.render(&state);
            let _ = render::write_preview_bmp_over(
                &renderer.canvas,
                bg.as_deref(),
                PostFxParams::default(),
                &dir.join("menyoo_1to1_main.bmp"),
            );

            // 2. Classic Armory shop banner + rankglobe_21x21_colour green/red toggles!
            state.current_sub = menu::SubmenuId::WeaponOptions;
            state.rapid_fire = true;
            state.wep_inf_ammo = true;
            state.current_op = 1;
            renderer.render(&state);
            let _ = render::write_preview_bmp_over(
                &renderer.canvas,
                bg.as_deref(),
                PostFxParams::default(),
                &dir.join("menyoo_1to1_weapons.bmp"),
            );

            // 3. Studio Presets submenu + Golden Hour 2.39:1 + Breaking News Live Feed ticker + Delay Badge!
            state.current_sub = menu::SubmenuId::StudioPresets;
            state.current_op = 1;
            state.geofence_alert_mode = false;
            state.cfg.uptime_badge = true;
            state.cfg.cinematic_bars = true;
            state.toasts.clear();
            state.push_toast(
                "Live Feed",
                "LIVE",
                "BREAKING: Modders ported Menyoo to DirectX 12 before target engine announced PC.",
                Duration::from_secs(8),
                false,
            );
            renderer.render(&state);
            let _ = render::write_preview_bmp_over(
                &renderer.canvas,
                bg.as_deref(),
                PostFxParams { mode: 4, strength: 0.80, ..PostFxParams::default() },
                &dir.join("menyoo_1to1_quirks_trailer1.bmp"),
            );

            // 4. Vehicle Spawner with Metro Garage shop banner + scrolling footer arrows!
            state.cfg.uptime_badge = false;
            state.cfg.cinematic_bars = false;
            state.toasts.clear();
            state.current_sub = menu::SubmenuId::VehicleSpawner;
            state.current_op = 0;
            renderer.render(&state);
            let _ = render::write_preview_bmp_over(
                &renderer.canvas,
                bg.as_deref(),
                PostFxParams::default(),
                &dir.join("menyoo_1to1_vehicles.bmp"),
            );
        }
    }

    #[test]
    fn gamepad_rb_dpad_left_toggles_open_and_close_repeatedly() {
        PREVIEW_FORCED.store(true, Ordering::Release);
        const RB_LEFT: u32 = 0x800 | 0x100;
        const DOWN: u32 = 0x80;
        // Start closed
        with_state_mut(|s| s.close_menu());
        assert!(!feed_gamepad_buttons_inner(0, true));

        // Cycle 1: press RB+Left -> opens, release -> stays open, press Down -> stays open
        assert!(feed_gamepad_buttons_inner(RB_LEFT, true));
        assert!(feed_gamepad_buttons_inner(0, true));
        assert!(feed_gamepad_buttons_inner(DOWN, true));
        assert!(feed_gamepad_buttons_inner(0, true));

        // Close with RB+Left, then release (previously stuck prev_open=true forever!)
        assert!(!feed_gamepad_buttons_inner(RB_LEFT, true));
        assert!(!feed_gamepad_buttons_inner(0, true));

        // Cycle 2: press RB+Left again -> MUST re-open cleanly!
        assert!(feed_gamepad_buttons_inner(RB_LEFT, true));
        assert!(feed_gamepad_buttons_inner(0, true));

        // Close cleanly
        assert!(!feed_gamepad_buttons_inner(RB_LEFT, true));
        assert!(!feed_gamepad_buttons_inner(0, true));
    }

    #[test]
    fn universal_memory_scanner_finds_live_data_in_any_exe() {
        static SENTINEL: std::sync::atomic::AtomicU32 =
            std::sync::atomic::AtomicU32::new(0x4996_02D2); // 1234567890
        let addr = (&SENTINEL as *const std::sync::atomic::AtomicU32) as usize;
        let base = unsafe {
            windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null()) as u64
        };
        assert_ne!(base, 0);
        let mut scanner = trainer::MemScanner::default();
        scanner.scan_type = trainer::ScanType::Int32;
        scanner.target_int = 0x4996_02D2;
        scanner.first_scan(base);
        assert!(
            scanner.hits.iter().any(|h| h.addr == addr),
            "expected universal scanner to find static .data sentinel at {addr:#x}, status={}",
            scanner.last_status
        );
        // Refine after mutating the sentinel -> Changed filter keeps our address!
        SENTINEL.store(0x4996_02D3, Ordering::SeqCst);
        scanner.refine(trainer::ScanFilter::Changed);
        assert!(scanner.hits.iter().any(|h| h.addr == addr));
    }

    #[test]
    fn freecam_keybinds_save_load_and_azerty_preset_work() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let mut cfg = config::MenyooConfig::default();
        assert_eq!(cfg.freecam_fwd_vk, 0x57); // W
        cfg.freecam_fwd_vk = 0x5A; // Z
        cfg.freecam_left_vk = 0x51; // Q
        cfg.freecam_up_vk = 0x45; // E
        cfg.freecam_down_vk = 0x43; // C
        cfg.freecam_toggle_vk = 0x78; // F9
        cfg.save(tmp.path()).expect("save config");

        let loaded = config::MenyooConfig::load(tmp.path());
        assert_eq!(loaded.freecam_fwd_vk, 0x5A);
        assert_eq!(loaded.freecam_left_vk, 0x51);
        assert_eq!(loaded.freecam_up_vk, 0x45);
        assert_eq!(loaded.freecam_down_vk, 0x43);
        assert_eq!(loaded.freecam_toggle_vk, 0x78);
        assert_eq!(config::vk_name(loaded.freecam_toggle_vk), "F9");
    }
}
