//! Offline Scarlett script-native dispatcher and player progress actions.
//! Rust adaptation of the GTAVI Master script UpdateAll dispatcher, attribute
//! synchronization and six-part armor/stamina logic (MIT; see
//! docs/licenses/gta6master-MIT.txt). Source pinned to c274e4d0ee0753a1a52e620675276633a5c7c5b8.
//! https://github.com/oakboat/gta6master
//! No native calls from Menyoo's simulation/render thread and no TLS impersonation.
use crate::trainer::{self, RvaTable, FastSafeReader, safe_read};
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use minhook::MinHook;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleExW;
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE, PAGE_EXECUTE_READ,
    PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY, PAGE_GUARD, PAGE_NOACCESS, VirtualQuery,
};

#[derive(Clone, Copy, Debug)]
pub enum FitnessAction {
    Probe,
    ProbeCharacter(u8),
    Progress { character: u8, mask: u8, max: bool },
    Boost { kind: u8, on: bool },
    RefillFocus,
    RefillStamina,
    RefillHealth,
    SetArmor,
}
pub const ACTIVE_CHARACTER: u8 = 2;
pub const NAMES: [&str; 4] = ["Health", "Stamina / Cardio", "Melee / Strength", "Focus"];
const CHARACTERS: [u32; 2] = [0x2FE5_AF54, 0x257E_5BAC]; // Lucia, Jason
const STAT_SCOPES: [u32; 2] = [0xB363_4B85, 0x2535_0E5C];
const ATTRIBUTE_ITEMS: [u32; 4] = [0x9DCA_FF51, 0xBCE5_4899, 0x5370_CE85, 0x3FCF_821A];
const STAT_KINDS: [u32; 2] = [0xE118_B47E, 0x87F4_1B44];

type Native = (u64, u64);
const CURRENT_CHAR: Native = (0x044F_EFD0, 0x726F_FB79_50D1_EB82);
const STAT_GET: Native = (0x04BF_3C60, 0x5BEA_2E0B_9957_1F5A);
const STAT_SET: Native = (0x04BF_8730, 0xC944_1974_E6FA_0BD7);
const SAVE_STAT_GET: Native = (0x0446_3DE0, 0x37FD_10C1_8980_43D5);
const SAVE_STAT_SET: Native = (0x0446_40B0, 0x6A19_A111_5B22_0A20);
const PED_ID: Native = (0x0450_13E0, 0x2DFE_46C8_D8A0_DAA1); // GET_PLAYER_PED(0)
const EXISTS: Native = (0x03C0_7510, 0xD1F0_E988_2BD4_2914);
const FOCUS_GET: Native = (0x0450_1440, 0xCB46_5154_10D6_6217);
const FOCUS_SET: Native = (0x0450_8320, 0x74C5_D2DA_F356_C98E);
const ARMOR_GET: Native = (0x04BC_B960, 0x8A0D_0444_46E8_FB87);
const ARMOR_MAX: Native = (0x04BC_D1B0, 0x9B2B_5774_6024_69A3);
const ARMOR_SET: Native = (0x04BD_79E0, 0xC335_7AF4_A6E5_DEC9);
const STAMINA_GET: Native = (0x04BC_D8D0, 0x76C5_574A_88A5_E358);
const STAMINA_MAX: Native = (0x04BC_D340, 0x49EC_11AA_34BD_501D);
const STAMINA_SET: Native = (0x04BD_54C0, 0x7640_5DE0_98A9_7F2F);
const HEALTH_GET: Native = (0x03C0_9F50, 0x158C_3F08_7DC9_7878);
const HEALTH_MAX: Native = (0x04BC_D2C0, 0x17CD_B10C_B8FF_5BE9);
const HEALTH_SET: Native = (0x03C1_3BE0, 0x7420_54EA_53D8_9812);
const BOOSTS: [Native; 3] = [
    (0x0450_7F50, 0xB47A_FE1F_79A7_F3AB),
    (0x0450_8430, 0x5C73_00FD_B87C_96D6),
    (0x0450_82A0, 0x2156_8C71_16B0_B85B),
];

#[derive(Clone, Copy, Debug)]
pub struct FitnessSnapshot {
    pub character: u32,
    pub current: [i32; 4],
    pub paired: [i32; 4],
}
static SNAPSHOT: Mutex<Option<FitnessSnapshot>> = Mutex::new(None);
static STATUS: AtomicU8 = AtomicU8::new(0);
static EPOCH: AtomicU64 = AtomicU64::new(1);

pub fn context_status() -> &'static str {
    match STATUS.load(Ordering::Acquire) {
        1 => "Locating UpdateAll",
        2 => "Waiting for script tick",
        3 => "Executing on UpdateAll",
        4 => "Last script request completed",
        5 => "Last script request failed",
        6 => "Script tick timeout",
        7 => "UpdateAll hook installation failed",
        8 => "Request cancelled",
        _ => "Not checked",
    }
}

pub fn snapshot() -> Option<FitnessSnapshot> {
    SNAPSHOT.try_lock().ok().and_then(|s| *s)
}
pub fn enabled(r: &RvaTable) -> bool { r.experimental_fitness_native == 1 }
pub fn character_name(id: u32) -> &'static str {
    match id {
        0x2FE5_AF54 => "Lucia",
        0x257E_5BAC => "Jason",
        _ => "Unknown character",
    }
}

#[derive(Clone, Copy)]
struct CodeRange { start: u64, end: u64 }
impl CodeRange {
    fn contains(self, rva: u64, len: u64) -> bool {
        rva >= self.start && rva.checked_add(len).is_some_and(|end| end <= self.end)
    }
}
fn text_range(base: u64) -> Option<CodeRange> {
    let pe = base.checked_add(u64::from(safe_read::<u32>((base + 0x3C) as usize)?))?;
    let count = safe_read::<u16>((pe + 6) as usize)?;
    let optional = safe_read::<u16>((pe + 20) as usize)?;
    if count == 0 || count > 96 || !(0xF0..=0x400).contains(&optional) { return None; }
    for i in 0..u64::from(count) {
        let header = pe + 24 + u64::from(optional) + i * 40;
        let name = safe_read::<[u8; 8]>(header as usize)?;
        if &name[..5] != b".text" { continue; }
        let size = u64::from(safe_read::<u32>((header + 8) as usize)?);
        let start = u64::from(safe_read::<u32>((header + 12) as usize)?);
        let chars = safe_read::<u32>((header + 36) as usize)?;
        let end = start.checked_add(size)?;
        if start == 0 || size == 0 || end > 0x0B06_D000 || chars & 0x2000_0000 == 0 { return None; }
        return Some(CodeRange { start, end });
    }
    None
}


/// Check the native stub's own embedded hash on its negative-argument-count branch.
/// The branch target must stay forward, within the title executable section.
fn stub_hash(base: u64, text: CodeRange, rva: u64) -> Option<u64> {
    if !text.contains(rva, 64) { return None; }
    let b = safe_read::<[u8; 64]>((base + rva) as usize)?;
    for i in 0..54 {
        if b[i..i+4] != [0x83,0x79,0x10,0x00] { continue; }
        for k in i+4..(i+16).min(63) {
            let target = if b[k] == 0x78 {
                (k as i64) + 2 + i64::from(b[k+1] as i8)
            } else if k + 6 <= b.len() && b[k] == 0x0F && b[k+1] == 0x88 {
                let rel = i32::from_le_bytes(b[k+2..k+6].try_into().ok()?);
                (k as i64) + 6 + i64::from(rel)
            } else { continue; };
            if !(1..=4096).contains(&target) { return None; }
            let at = rva.checked_add(target as u64)?;
            if !text.contains(at, 25) { return None; }
            let branch = safe_read::<[u8; 25]>((base + at) as usize)?;
            for m in 0..16 {
                if branch[m] == 0x48 && (0xB8..=0xBF).contains(&branch[m+1]) {
                    return Some(u64::from_le_bytes(branch[m+2..m+10].try_into().ok()?));
                }
            }
            return None;
        }
        return None;
    }
    None
}



fn executable_address(addr: u64) -> bool {
    if addr < 0x10000 { return false; }
    let mut mbi = MEMORY_BASIC_INFORMATION::default();
    let n = unsafe { VirtualQuery(addr as *const _, &mut mbi, std::mem::size_of::<MEMORY_BASIC_INFORMATION>()) };
    n != 0 && mbi.State == MEM_COMMIT && mbi.Protect & (PAGE_GUARD | PAGE_NOACCESS) == 0
        && mbi.Protect & (PAGE_EXECUTE | PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY) != 0
}

// Unlike the obsolete GS TLS scanner, this signature is independent of VIctory's
// TLS rewrite. Restrict matches to real PE x64 function entries.
const UPDATE_ALL_SIGNATURE: [u8; 19] = [
    0x41,0x57,0x41,0x56,0x56,0x57,0x55,0x53,0x48,0x83,0xEC,0x28,0x48,0x8D,0xB1,0x10,0x07,0,0,
];
fn exception_directory(base: u64) -> Option<(u64, usize)> {
    let pe = base.checked_add(u64::from(safe_read::<u32>((base + 0x3C) as usize)?))?;
    let count = safe_read::<u32>((pe + 24 + 108) as usize)?;
    if count < 4 { return None; }
    let [rva, size] = safe_read::<[u32;2]>((pe + 24 + 112 + 3 * 8) as usize)?;
    let len = size as usize;
    if rva == 0 || len < 12 || len % 12 != 0 || len / 12 > 2_000_000
        || u64::from(rva) + u64::from(size) > 0x0B06_D000 { return None; }
    Some((base + u64::from(rva), len / 12))
}

fn find_update_all(base: u64, text: CodeRange) -> Result<u64, &'static str> {
    let (directory, count) = exception_directory(base).ok_or("PE exception directory unavailable.")?;
    let mut reader = FastSafeReader::new();
    let mut found = None;
    for i in 0..count {
        let [start,end,_] = reader.read::<[u32;3]>((directory + 12 * i as u64) as usize)
            .ok_or("PE exception record unreadable.")?;
        let (start,end) = (u64::from(start),u64::from(end));
        if end.saturating_sub(start) < UPDATE_ALL_SIGNATURE.len() as u64 || !text.contains(start,end-start) {
            continue;
        }
        let addr = base + start;
        if reader.read::<u8>(addr as usize) != Some(UPDATE_ALL_SIGNATURE[0]) { continue; }
        if reader.read::<[u8;19]>(addr as usize) != Some(UPDATE_ALL_SIGNATURE) { continue; }
        if found.is_some_and(|old| old != addr) { return Err("Script UpdateAll signature is ambiguous."); }
        found = Some(addr);
    }
    found.ok_or("Script UpdateAll function signature not found.")
}

static INSTALLED_BASE: Mutex<Option<u64>> = Mutex::new(None);
static ORIGINAL_UPDATE: AtomicUsize = AtomicUsize::new(0);
struct Request { base: u64, action: FitnessAction, epoch: u64, queued: Instant }
static REQUEST: Mutex<Option<Request>> = Mutex::new(None);

fn notify(message: &'static str, success: bool) {
    crate::hook::report_trainer_notice("Fitness / Buffs", message, success);
}

fn install_script_hook(base: u64) -> Result<(), &'static str> {
    let mut installed = INSTALLED_BASE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(old) = *installed {
        return if old == base { Ok(()) } else { Err("Title image changed; restart game before using natives.") };
    }
    if !trainer::known_waypoint_build(base) { return Err("Unsupported Scarlett executable."); }
    let text = text_range(base).ok_or("Title executable section unavailable.")?;
    // Check an independently documented native stub before touching script code.
    if stub_hash(base, text, PED_ID.0) != Some(PED_ID.1) { return Err("GET_PLAYER_PED handler hash mismatch."); }
    STATUS.store(1, Ordering::Release);
    let addr = find_update_all(base, text)?;
    if !executable_address(addr) { return Err("Script UpdateAll address is not executable."); }
    let target = addr as *mut c_void;
    let callback = update_detour as *const () as *mut c_void;
    let original = unsafe { MinHook::create_hook(target, callback) }.map_err(|e| {
        tracing::error!(?e, "Create script UpdateAll hook failed");
        "Could not create script UpdateAll hook."
    })?;
    if original.is_null() {
        let _ = unsafe { MinHook::remove_hook(target) };
        return Err("MinHook returned no original UpdateAll trampoline.");
    }

    // The existing Menyoo proxy is process-lifetime. Keep this callback mapped
    // even if an external loader attempts FreeLibrary while a detour is in flight.
    // Reloading config cancels work; a process restart removes the detour.
    let mut module = std::ptr::null_mut();
    let pinned = unsafe { GetModuleHandleExW(0x0000_0004 | 0x0000_0001, callback as *const u16, &mut module) };
    if pinned == 0 {
        let _ = unsafe { MinHook::remove_hook(target) };
        return Err("Could not retain Menyoo module for script hook lifetime.");
    }
    ORIGINAL_UPDATE.store(original as usize, Ordering::Release);
    if let Err(e) = unsafe { MinHook::enable_hook(target) } {
        tracing::error!(?e, "Enable script UpdateAll hook failed");
        let _ = unsafe { MinHook::remove_hook(target) };
        return Err("Could not enable script UpdateAll hook.");
    }
    *installed = Some(base);
    tracing::info!(rva = addr - base, "GTAVI Master-style script UpdateAll hook installed");
    Ok(())
}

pub fn clear() {
    EPOCH.fetch_add(1, Ordering::AcqRel);
    if let Ok(mut q) = REQUEST.try_lock() { *q = None; }
    *SNAPSHOT.lock().unwrap_or_else(|e| e.into_inner()) = None;
    STATUS.store(8, Ordering::Release);
}

pub fn submit(base: u64, r: &RvaTable, action: FitnessAction) -> Result<(), &'static str> {
    if !enabled(r) { return Err("Experimental native backend disabled in rvas.json."); }
    let epoch = EPOCH.load(Ordering::Acquire);
    let mut pending = REQUEST.try_lock().map_err(|_| "Script native dispatcher busy.")?;
    if pending.as_ref().is_some_and(|p| p.epoch == epoch) { return Err("A script-native request is already pending."); }
    if let Err(reason) = install_script_hook(base) {
        STATUS.store(7, Ordering::Release);
        return Err(reason);
    }
    if EPOCH.load(Ordering::Acquire) != epoch { return Err("RVA configuration changed during script hook setup."); }
    *pending = Some(Request { base, action, epoch, queued: Instant::now() });
    STATUS.store(2, Ordering::Release);
    Ok(())
}

pub fn poll_timeout() {
    if let Ok(mut q) = REQUEST.try_lock()
        && q.as_ref().is_some_and(|r| r.queued.elapsed() >= Duration::from_secs(10))
    {
        *q = None;
        STATUS.store(6, Ordering::Release);
        notify("No script UpdateAll tick within 10 seconds; request cancelled.", false);
    }
}

extern "system" fn update_detour(collection: *mut c_void) {
    let addr = ORIGINAL_UPDATE.load(Ordering::Acquire);
    if addr == 0 { return; }
    let original: extern "system" fn(*mut c_void) = unsafe { std::mem::transmute(addr) };
    original(collection);

    // Reentrant/parallel UpdateAll calls do not drain the same job. No main-hook
    // lock is held, and the engine's original update is always called first.
    let Ok(mut pending) = REQUEST.try_lock() else { return; };
    let Some(job) = pending.take() else { return; };
    if job.epoch != EPOCH.load(Ordering::Acquire) { return; }
    if job.queued.elapsed() >= Duration::from_secs(10) {
        STATUS.store(6, Ordering::Release);
        notify("Script-native request expired before execution.", false);
        return;
    }
    STATUS.store(3, Ordering::Release);
    let result = Session::open(job.base).and_then(|s| run_action(&s, job.action));
    if EPOCH.load(Ordering::Acquire) != job.epoch {
        *SNAPSHOT.lock().unwrap_or_else(|e| e.into_inner()) = None;
        STATUS.store(8, Ordering::Release);
        return;
    }
    match result {
        Ok(message) => { STATUS.store(4, Ordering::Release); notify(message, true); }
        Err(reason) => { STATUS.store(5, Ordering::Release); notify(reason, false); }
    }
}

#[repr(C)]
struct Context {
    args: *mut u64,
    result: *mut u64,
    arg_count: u32,
    return_count: u32,
}
#[repr(align(16))]
struct Aligned<const N: usize>([u64; N]);

// The constructor is private to the UpdateAll dispatcher. The current native
// ABI retains the VM's return-cell count; scalar/Guid/void are 1/2/0 cells.
struct Session { base: u64, text: CodeRange }
impl Session {
    fn open(base: u64) -> Result<Self, &'static str> {
        if !trainer::known_waypoint_build(base) { return Err("Scarlett build validation failed."); }
        let text = text_range(base).ok_or("Title executable section unavailable.")?;
        Ok(Self { base, text })
    }
    fn handler(&self, native: Native) -> Result<u64, &'static str> {
        if stub_hash(self.base, self.text, native.0) != Some(native.1) {
            tracing::warn!(rva = native.0, hash = native.1, "Native handler hash mismatch");
            return Err("Native handler hash does not match this executable.");
        }
        Ok(self.base + native.0)
    }
    fn preflight(&self, natives: &[Native]) -> Result<(), &'static str> {
        for &native in natives { self.handler(native)?; }
        Ok(())
    }
    fn call(&self, native: Native, args: &[u64], return_count: u32) -> Result<[u64;4], &'static str> {
        if args.len() > 32 || return_count > 4 { return Err("Invalid native call frame."); }
        let address = self.handler(native)?;
        let mut a = Aligned([0u64;32]);
        a.0[..args.len()].copy_from_slice(args);
        let mut result = Aligned([u64::MAX;4]);
        let mut ctx = Context {
            args: a.0.as_mut_ptr(),
            result: if return_count == 0 { std::ptr::null_mut() } else { result.0.as_mut_ptr() },
            arg_count: args.len() as u32, return_count,
        };
        let handler: extern "system" fn(*mut Context) = unsafe { std::mem::transmute(address as usize) };
        handler(&mut ctx);
        Ok(result.0)
    }
    fn scalar(&self, native: Native, args: &[u64]) -> Result<u32, &'static str> {
        let value = self.call(native,args,1)?[0] as u32;
        if value == u32::MAX { Err("Native returned no usable scalar.") } else { Ok(value) }
    }
    fn flag(&self, native: Native, args: &[u64]) -> Result<bool, &'static str> {
        match self.call(native,args,1)?[0] as u8 {
            0 => Ok(false), 1 => Ok(true), _ => Err("Invalid native boolean result."),
        }
    }
    fn float(&self, native: Native, args: &[u64]) -> Result<f32, &'static str> {
        let value = f32::from_bits(self.scalar(native,args)?);
        if value.is_finite() { Ok(value) } else { Err("Invalid native floating point result.") }
    }
    fn character(&self) -> Result<u32, &'static str> {
        let character = self.scalar(CURRENT_CHAR,&[])?;
        if !CHARACTERS.contains(&character) { return Err("No supported active Story Mode character."); }
        Ok(character)
    }
    fn ped(&self) -> Result<[u64;2], &'static str> {
        self.character()?;
        let ret = self.call(PED_ID,&[0],2)?;
        let ped = [ret[0],ret[1]];
        if ped == [0,0] || ped.contains(&u64::MAX) || !self.flag(EXISTS,&ped)? {
            return Err("Local player GUID is unavailable.");
        }
        Ok(ped)
    }
    fn target_character(&self, character: u8) -> Result<usize, &'static str> {
        if character == ACTIVE_CHARACTER {
            let active = self.character()?;
            CHARACTERS.iter().position(|&id| id == active).ok_or("Unknown current character.")
        } else if character < 2 { Ok(character as usize) }
        else { Err("Invalid character selection.") }
    }
    fn get_rank(&self, character: u32, slot: u32) -> Result<i32, &'static str> {
        let value = self.scalar(STAT_GET,&[character as u64,slot as u64])? as i32;
        if !(0..=100).contains(&value) { return Err("Attribute value outside upstream 0-100 range."); }
        Ok(value)
    }
    fn probe(&self, index: usize) -> Result<FitnessSnapshot, &'static str> {
        let character = CHARACTERS[index];
        let mut current = [0;4]; let mut paired = [0;4];
        for i in 0..4 {
            current[i] = self.get_rank(character,i as u32)?;
            paired[i] = self.get_rank(character,i as u32 + 30)?;
        }
        let result = FitnessSnapshot { character,current,paired };
        *SNAPSHOT.lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
        tracing::info!(character, ?current, ?paired, "GTAVI Master attribute slots 0..3 / 30..33");
        Ok(result)
    }
}

#[repr(C, align(16))]
struct StatId { kind: u32, item: u32, scope: u32, index: i32 }

fn progress_target(current: i32, paired: i32, max: bool) -> Option<i32> {
    if !(0..=100).contains(&current) || !(0..=100).contains(&paired) { return None; }
    Some(if max { 100 } else { (current.max(paired)+10).min(100) })
}

fn apply_attributes(session: &Session, character: u8, mask: u8, max: bool) -> Result<&'static str,&'static str> {
    if mask == 0 || mask & !0xF != 0 { return Err("Invalid attribute selection."); }
    session.preflight(&[STAT_GET,STAT_SET,SAVE_STAT_SET,SAVE_STAT_GET])?;
    let index = session.target_character(character)?;
    let data = session.probe(index)?;
    // Preflight both paired slots before applying any selected attribute.
    let mut values = [None;4];
    for i in 0..4 {
        if mask & (1 << i) != 0 {
            values[i] = Some(progress_target(data.current[i],data.paired[i],max).ok_or("Invalid paired attribute values.")?);
        }
    }
    *SNAPSHOT.lock().unwrap_or_else(|e| e.into_inner()) = None;
    for (i,target) in values.into_iter().enumerate() {
        let Some(target) = target else { continue; };
        if character == ACTIVE_CHARACTER && session.character()? != data.character {
            return Err("Active character changed; earlier attribute writes may have applied.");
        }
        for slot in [i as u32,i as u32+30] {
            session.call(STAT_SET,&[data.character as u64,slot as u64,target as u64],0)?;
            if session.get_rank(data.character,slot)? != target {
                return Err("Attribute rank readback mismatch; some values may have changed.");
            }
        }
        for kind in STAT_KINDS {
            let id = StatId { kind,item: ATTRIBUTE_ITEMS[i],scope: STAT_SCOPES[index],index:-1 };
            let ptr = &id as *const StatId as u64;
            if !session.flag(SAVE_STAT_SET,&[ptr,target as u64])? {
                return Err("Paired save-stat update failed; earlier rank changes may have applied.");
            }
            let mut actual = i32::MIN;
            if !session.flag(SAVE_STAT_GET,&[ptr,&mut actual as *mut i32 as u64])? || actual != target {
                return Err("Save-stat readback mismatch; earlier writes may have applied.");
            }
        }
    }
    session.probe(index)?;
    Ok("Attribute ranks, paired values and save-stat readback verified.")
}

fn refill_armor(session: &Session, ped: [u64;2]) -> Result<&'static str,&'static str> {
    session.preflight(&[ARMOR_GET,ARMOR_MAX,ARMOR_SET])?;
    let [lo,hi] = ped;
    let mut parts = Vec::new();
    for part in 0..6u64 {
        let maximum = session.float(ARMOR_MAX,&[lo,hi,part])?;
        let actual = session.float(ARMOR_GET,&[lo,hi,part])?;
        if maximum > 0.0 && maximum <= 100_000.0 && actual >= 0.0 {
            parts.push((part,maximum));
        }
    }
    if parts.is_empty() { return Err("No equipped armor part with a valid capacity; equip a vest first."); }
    for (part,maximum) in parts {
        session.call(ARMOR_SET,&[lo,hi,maximum.to_bits() as u64,part],0)?;
        let actual = session.float(ARMOR_GET,&[lo,hi,part])?;
        if actual < maximum - (maximum * 0.01).max(0.01) {
            return Err("Armor part readback failed; earlier parts may have refilled.");
        }
    }
    Ok("Equipped armor parts refilled and verified.")
}

fn run_action(session: &Session, action: FitnessAction) -> Result<&'static str,&'static str> {
    // All operations require a live current local Story Mode ped. Explicit
    // attributes may target either protagonist, but never a non-story key.
    let ped = session.ped()?;
    let [lo,hi] = ped;
    match action {
        FitnessAction::Probe | FitnessAction::ProbeCharacter(_) => {
            *SNAPSHOT.lock().unwrap_or_else(|e| e.into_inner()) = None;
            let character = match action { FitnessAction::ProbeCharacter(c) => c,_ => ACTIVE_CHARACTER };
            session.probe(session.target_character(character)?)?;
            Ok("Four attribute ranks and paired values read.")
        }
        FitnessAction::Progress {character,mask,max} => apply_attributes(session,character,mask,max),
        FitnessAction::Boost {kind,on} => {
            let native = *BOOSTS.get(kind as usize).ok_or("Invalid buff type.")?;
            session.call(native,&[lo,hi,u64::from(on),1],0)?;
            Ok(if on {"Buff native enabled; check in-game icon."} else {"Buff native disabled; check in-game icon."})
        }
        FitnessAction::RefillFocus => {
            session.preflight(&[FOCUS_GET,FOCUS_SET])?;
            let old = session.float(FOCUS_GET,&[lo,hi,0])?;
            if !(0.0..=1.01).contains(&old) { return Err("Focus meter scale not verified."); }
            session.call(FOCUS_SET,&[lo,hi,0,1.0f32.to_bits() as u64],0)?;
            if !(0.99..=1.01).contains(&session.float(FOCUS_GET,&[lo,hi,0])?) { return Err("Focus meter readback mismatch."); }
            Ok("Focus meter verified full.")
        }
        FitnessAction::RefillStamina => {
            session.preflight(&[STAMINA_GET,STAMINA_MAX,STAMINA_SET])?;
            let max = session.float(STAMINA_MAX,&ped)?;
            if max <= 0.0 || max > 100_000.0 { return Err("Stamina maximum unavailable."); }
            session.call(STAMINA_SET,&[lo,hi,1.0f32.to_bits() as u64],0)?;
            if session.float(STAMINA_GET,&ped)? < max * 0.98 { return Err("Stamina readback did not reach full."); }
            Ok("Stamina refill verified.")
        }
        FitnessAction::RefillHealth => {
            session.preflight(&[HEALTH_GET,HEALTH_MAX,HEALTH_SET])?;
            let max = session.scalar(HEALTH_MAX,&ped)? as i32;
            if !(1..=1_000_000).contains(&max) { return Err("Player max health unavailable."); }
            session.call(HEALTH_SET,&[lo,hi,max as u64,0,0,0,0],0)?;
            if (session.scalar(HEALTH_GET,&ped)? as i32) < max { return Err("Health readback did not reach maximum."); }
            Ok("Health refill verified.")
        }
        FitnessAction::SetArmor => refill_armor(session,ped),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_context_and_save_stat_layout() {
        assert_eq!(std::mem::size_of::<Context>(),24);
        assert_eq!(std::mem::offset_of!(Context,arg_count),16);
        assert_eq!(std::mem::offset_of!(Context,return_count),20);
        assert_eq!(std::mem::size_of::<StatId>(),16);
        assert_eq!(std::mem::offset_of!(StatId,index),12);
        assert_eq!(std::mem::align_of::<Aligned<32>>(),16);
    }
    #[test]
    fn paired_progress_never_decreases_and_caps_at_100() {
        assert_eq!(progress_target(5,20,false),Some(30));
        assert_eq!(progress_target(97,100,false),Some(100));
        assert_eq!(progress_target(1,1,true),Some(100));
        assert_eq!(progress_target(101,100,false),None);
    }
    #[test]
    fn protagonist_keys_match_upstream() {
        assert_eq!(character_name(CHARACTERS[0]),"Lucia");
        assert_eq!(character_name(CHARACTERS[1]),"Jason");
        assert_eq!(character_name(0),"Unknown character");
    }
}
