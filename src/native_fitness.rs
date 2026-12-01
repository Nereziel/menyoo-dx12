//! Experimental, limited GTA VI script-native bridge for offline fitness actions.
//! The documented handler RVAs are candidates, NOT direct C++ function entry points.
//! Sources: https://github.com/ragetools/vi-natives (xboxsx-930)
//! ABI and TLS/hash-stub research: https://github.com/RAGEngineer/GTAVI-Native-Database
//! The Xbox VM and VIctory TLS layout are independently documented in ScriptHook VI:
//! https://github.com/modpapi/scripthook-vi/tree/505c54aa90cecba32b4bcf3b325e5c89a20ca0d6
//! Require the known executable, matching handler hash and a local story script
//! context. If needed, use the title's own balanced scope enter/leave on an
//! instance belonging to this OS thread. Never steal another thread's TLS.
use crate::trainer::{self, RvaTable, safe_read};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE, PAGE_EXECUTE_READ,
    PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY, PAGE_GUARD, PAGE_NOACCESS, VirtualQuery,
};

#[derive(Clone, Copy, Debug)]
pub enum FitnessAction {
    Probe,
    Progress { mask: u8, max: bool },
    Boost { kind: u8, on: bool },
    RefillFocus,
    SetArmor,
}

const RAW_SLOTS: [u32; 3] = [0, 1, 3];
pub const NAMES: [&str; 3] = ["Strength", "Cardio", "Focus"];
const CURRENT_CHAR: (u64, u64) = (0x044F_EFD0, 0x726F_FB79_50D1_EB82);
const STAT_GET: (u64, u64) = (0x04BF_3C60, 0x5BEA_2E0B_9957_1F5A);
const STAT_SET: (u64, u64) = (0x04BF_8730, 0xC944_1974_E6FA_0BD7);
const PED_ID: (u64, u64) = (0x0450_4480, 0x6471_F11F_F69D_8A77);
const FOCUS_GET: (u64, u64) = (0x0450_1440, 0xCB46_5154_10D6_6217);
const FOCUS_SET: (u64, u64) = (0x0450_8320, 0x74C5_D2DA_F356_C98E);
const ARMOR_SET: (u64, u64) = (0x04BD_7A70, 0x3447_39AA_F8F2_9535);
const BOOSTS: [(u64, u64); 3] = [
    (0x0450_7F50, 0xB47A_FE1F_79A7_F3AB),
    (0x0450_8430, 0x5C73_00FD_B87C_96D6),
    (0x0450_82A0, 0x2156_8C71_16B0_B85B),
];

#[derive(Clone, Copy, Debug)]
pub struct FitnessSnapshot {
    pub character: u32,
    pub current: [i32; 3],
    pub maximum: [i32; 3],
}
static SNAPSHOT: Mutex<Option<FitnessSnapshot>> = Mutex::new(None);
// Latch an inconsistent scope for the rest of the process; a reload must not
// hide an engine-context restoration problem.
static CONTEXT_BROKEN: AtomicBool = AtomicBool::new(false);
static CONTEXT_STATUS: AtomicU8 = AtomicU8::new(0);

pub fn context_status() -> &'static str {
    match CONTEXT_STATUS.load(Ordering::Acquire) {
        1 => "Xbox TLS / VM layout verified",
        2 => "Host TLS block unavailable",
        3 => "No local story script instance",
        4 => "Last call: existing script context",
        5 => "Last call: engine script scope",
        6 => "Unsupported TLS / VM layout",
        7 => "Scope error - restart game",
        8 => "Native handler hash mismatch",
        9 => "Active TLS thread not locally owned",
        _ => "Not checked",
    }
}

pub fn snapshot() -> Option<FitnessSnapshot> {
    SNAPSHOT.try_lock().ok().and_then(|s| *s)
}
pub fn clear() {
    *SNAPSHOT.lock().unwrap_or_else(|e| e.into_inner()) = None;
    if !CONTEXT_BROKEN.load(Ordering::Acquire) {
        CONTEXT_STATUS.store(0, Ordering::Release);
    }
}

pub fn enabled(r: &RvaTable) -> bool {
    r.experimental_fitness_native == 1
}

/// Indices are encoded as index+1: 0 means unconfirmed/disabled. No guessed
/// Strength/Cardio/Focus ordering is written by default.
pub fn mapped_slot(r: &RvaTable, kind: usize) -> Option<usize> {
    let configured = [r.fitness_strength_stat_plus1, r.fitness_cardio_stat_plus1, r.fitness_focus_stat_plus1];
    let encoded = *configured.get(kind)?;
    if encoded == 0 || configured.iter().filter(|&&v| v == encoded).count() != 1 {
        return None;
    }
    RAW_SLOTS.iter().position(|&slot| u64::from(slot) + 1 == encoded)
}

fn joaat(s: &str) -> u32 {
    let mut h = 0u32;
    for b in s.bytes() {
        h = h.wrapping_add(u32::from(b.to_ascii_lowercase()));
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
    }
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h.wrapping_add(h << 15)
}
pub fn character_name(id: u32) -> &'static str {
    if id == joaat("jason") { "Jason" }
    else if id == joaat("lucia") { "Lucia" }
    else { "Unknown character" }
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

// Exact locations on Xbox Series PE timestamp 0x6AF783D4. They are checked
// against the VM's own save/set/restore sequence and both scope prologues.
// ScriptHook VI research: script_call = 0x143DE1F10, scope_enter = 0x140066080,
// scope_leave = 0x140065FD0 (preferred image base 0x140000000).
const SCRIPT_CALL_RVA: u64 = 0x03DE_1F10;
const VM_THUNK_RVA: u64 = 0x03DE_2540;
const SCOPE_ENTER_RVA: u64 = 0x0006_6080;
const SCOPE_LEAVE_RVA: u64 = 0x0006_5FD0;
const THREAD_SLOT: u64 = 0x1478;
const INSTANCE_SLOTS: u64 = 0xF80;
const INSTANCE_VTABLE_RVA: u64 = 0x0655_EFE0;
const STORY_THREAD_VTABLE_RVA: u64 = 0x0656_0430;
const INSTANCE_OWNER_THREAD: u64 = 0x388;
const INSTANCE_PROGRAM: u64 = 0x380;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TlsAccess {
    Hardware,
    HostThunk(u64),
}

fn executable_address(addr: u64) -> bool {
    if addr < 0x10000 { return false; }
    let mut mbi = MEMORY_BASIC_INFORMATION::default();
    let n = unsafe {
        VirtualQuery(addr as *const _, &mut mbi, std::mem::size_of::<MEMORY_BASIC_INFORMATION>())
    };
    n != 0 && mbi.State == MEM_COMMIT
        && mbi.Protect & (PAGE_GUARD | PAGE_NOACCESS) == 0
        && mbi.Protect & (PAGE_EXECUTE | PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY) != 0
}

fn decode_tls_access(site: u64, bytes: &[u8; 9]) -> Option<TlsAccess> {
    if *bytes == [0x65,0x48,0x8B,0x04,0x25,0x58,0,0,0] {
        return Some(TlsAccess::Hardware);
    }
    // VIctory replaces the 9-byte GS load with CALL rel32 and 4 bytes of NOPs.
    // Accept the ordinary multi-byte NOP encodings, not arbitrary instructions.
    let nop = matches!(&bytes[5..],
        [0x0F,0x1F,0x40,0x00] | [0x66,0x0F,0x1F,0x00]
        | [0x90,0x90,0x90,0x90] | [0x66,0x66,0x66,0x90]
        | [0x66,0x90,0x66,0x90] | [0x90,0x90,0x66,0x90]
        | [0x66,0x90,0x90,0x90] | [0x90,0x66,0x90,0x90]
        | [0x0F,0x1F,0x04,0x00]);
    if bytes[0] != 0xE8 || !nop { return None; }
    let rel = i32::from_le_bytes(bytes[1..5].try_into().ok()?);
    let target = site.checked_add(5)?.checked_add_signed(i64::from(rel))?;
    (target >= 0x10000 && !(site..site.saturating_add(9)).contains(&target))
        .then_some(TlsAccess::HostThunk(target))
}

fn checked_vm_layout(base: u64, text: CodeRange) -> bool {
    const PREFIX: [u8;21] = [0x41,0x57,0x41,0x56,0x41,0x54,0x56,0x57,0x55,0x53,0x48,0x83,0xEC,0x30,0x48,0x8B,0x41,0x08,0x48,0x89,0xCE];
    const SAVE_SET: [u8;18] = [0x4C,0x8B,0x30,0x4D,0x8B,0xA6,0x78,0x14,0,0,0x49,0x89,0xB6,0x78,0x14,0,0,0xE8];
    const RESTORE: [u8;7] = [0x4D,0x89,0xA6,0x78,0x14,0,0];
    const LEN: usize = (VM_THUNK_RVA - SCRIPT_CALL_RVA) as usize;
    if !text.contains(SCRIPT_CALL_RVA, LEN as u64) || !text.contains(VM_THUNK_RVA, 1) {
        return false;
    }
    let Some(code) = safe_read::<[u8;LEN]>((base + SCRIPT_CALL_RVA) as usize) else { return false; };
    if code[..21] != PREFIX { return false; }
    let mut matches = 0;
    for (i, w) in code.windows(29).enumerate() {
        if w[..18] != SAVE_SET || w[22..29] != RESTORE { continue; }
        let rel = i32::from_le_bytes([w[18],w[19],w[20],w[21]]);
        let target = (SCRIPT_CALL_RVA + i as u64 + 22).checked_add_signed(i64::from(rel));
        if target == Some(VM_THUNK_RVA) { matches += 1; }
    }
    matches == 1
}

fn resolve_title_tls(base: u64, text: CodeRange, r: &RvaTable) -> Result<TlsAccess, &'static str> {
    // The old whole-.text GS signature was not valid after the host rewrote it.
    // Anchor on scope_leave's unchanged surrounding bytes and the VM sequence.
    const HEAD: [u8;10] = [0x41,0x56,0x56,0x57,0x55,0x53,0x48,0x83,0xEC,0x20];
    const TAIL: [u8;21] = [0x48,0x8B,0x71,0x10,0x48,0x89,0xCF,0x4C,0x8B,0x30,0x49,0x8B,0x86,0x78,0x14,0,0,0x80,0x78,0x11,0];
    const ENTER_HEAD: [u8;17] = [0x41,0x57,0x41,0x56,0x41,0x54,0x56,0x57,0x53,0x48,0x83,0xEC,0x28,0x4C,0x8D,0x7C,0x24];
    const ENTER_TAIL: [u8;16] = [0x49,0x89,0xCE,0x44,0x89,0xCB,0x4C,0x89,0xC7,0x48,0x89,0xD6,0x4C,0x89,0xF9,0xE8];
    if !text.contains(SCOPE_LEAVE_RVA, 40) || !text.contains(SCOPE_ENTER_RVA, 34)
        || !checked_vm_layout(base, text)
    {
        return Err("Xbox VM TLS save/restore layout mismatch.");
    }
    let leave = safe_read::<[u8;40]>((base + SCOPE_LEAVE_RVA) as usize)
        .ok_or("Script scope-leave code unreadable.")?;
    let enter = safe_read::<[u8;34]>((base + SCOPE_ENTER_RVA) as usize)
        .ok_or("Script scope-enter code unreadable.")?;
    if leave[..10] != HEAD || leave[19..40] != TAIL
        || enter[..17] != ENTER_HEAD || enter[18..34] != ENTER_TAIL
    {
        return Err("Xbox script scope signatures do not match.");
    }
    if r.native_tls_probe_rva != 0 && r.native_tls_probe_rva != SCOPE_LEAVE_RVA + 10 {
        tracing::warn!(legacy_probe = r.native_tls_probe_rva, "Ignoring obsolete TLS probe RVA; using checked scope-leave anchor");
    }
    let instruction: [u8;9] = leave[10..19].try_into().map_err(|_| "TLS instruction unavailable.")?;
    let access = decode_tls_access(base + SCOPE_LEAVE_RVA + 10, &instruction)
        .ok_or("Title TLS instruction is neither hardware GS load nor known VIctory thunk.")?;
    if let TlsAccess::HostThunk(target) = access {
        if !executable_address(target) { return Err("VIctory TLS thunk is not executable."); }
        tracing::debug!(target, "Resolved title TLS via host thunk");
    }
    Ok(access)
}

impl TlsAccess {
    #[cfg(target_arch = "x86_64")]
    fn block(self) -> Option<u64> {
        let array = match self {
            Self::Hardware => {
                let ptr: u64;
                unsafe { core::arch::asm!("mov {}, gs:[0x58]", out(reg) ptr, options(nostack, readonly, preserves_flags)); }
                ptr
            }
            Self::HostThunk(addr) => {
                if !executable_address(addr) { return None; }
                let get: extern "system" fn() -> u64 = unsafe { std::mem::transmute(addr as usize) };
                get()
            }
        };
        if array < 0x10000 { return None; }
        safe_read::<u64>(array as usize).filter(|&p| p > 0x10000)
    }

    #[cfg(not(target_arch = "x86_64"))]
    fn block(self) -> Option<u64> { None }
}

#[derive(Clone, Copy, Debug)]
struct LocalInstance {
    slot: usize,
    instance: u64,
    thread: u64,
    id: u32,
    state: u8,
}

fn local_instance(base: u64, tls: u64, slot: usize) -> Option<LocalInstance> {
    if slot >= 6 { return None; }
    let instance = safe_read::<u64>(tls.checked_add(INSTANCE_SLOTS + 8 * slot as u64)? as usize)
        .filter(|&p| p > 0x10000)?;
    if safe_read::<u64>(instance as usize) != Some(base + INSTANCE_VTABLE_RVA)
        || safe_read::<u32>((instance + 0x378) as usize) != Some(slot as u32)
    { return None; }
    let program = safe_read::<u64>((instance + INSTANCE_PROGRAM) as usize).filter(|&p| p > 0x10000)?;
    let thread = safe_read::<u64>((instance + INSTANCE_OWNER_THREAD) as usize).filter(|&p| p > 0x10000)?;
    let state = safe_read::<u8>((thread + 0x10) as usize)?;
    if safe_read::<u64>(thread as usize) != Some(base + STORY_THREAD_VTABLE_RVA)
        || safe_read::<u64>((thread + 8) as usize) != Some(instance)
        || safe_read::<u64>((thread + 0x20) as usize) != Some(program)
        || !matches!(state, 1 | 2)
    { return None; }
    Some(LocalInstance { slot, instance, thread, id: safe_read::<u32>((instance + 0x348) as usize)?, state })
}

#[repr(C, align(16))]
struct ScopeBuffer([u8; 0x80]);

struct OwnedScope {
    leave: extern "system" fn(*mut ScopeBuffer),
    buffer: Box<ScopeBuffer>,
    tls: u64,
    thread: u64,
    previous: u64,
}
impl Drop for OwnedScope {
    fn drop(&mut self) {
        // scope_leave assumes that its own thread is still installed. If the
        // engine unexpectedly changed it, do not act on somebody else's context.
        if safe_read::<u64>((self.tls + THREAD_SLOT) as usize) != Some(self.thread) {
            CONTEXT_BROKEN.store(true, Ordering::Release);
            CONTEXT_STATUS.store(7, Ordering::Release);
            tracing::error!("Fitness script scope lost its active thread; restart game");
            return;
        }
        (self.leave)(&mut *self.buffer);
        if safe_read::<u64>((self.tls + THREAD_SLOT) as usize) != Some(self.previous) {
            CONTEXT_BROKEN.store(true, Ordering::Release);
            CONTEXT_STATUS.store(7, Ordering::Release);
            tracing::error!("Fitness script scope did not restore previous TLS; restart game");
        }
    }
}

struct ScriptContext {
    base: u64,
    tls: u64,
    local: LocalInstance,
    _scope: Option<OwnedScope>,
}

impl ScriptContext {
    fn open(base: u64, text: CodeRange, r: &RvaTable) -> Result<Self, &'static str> {
        if CONTEXT_BROKEN.load(Ordering::Acquire) { return Err("Previous script scope restoration failed; restart game."); }
        let access = resolve_title_tls(base, text, r).inspect_err(|_| CONTEXT_STATUS.store(6, Ordering::Release))?;
        CONTEXT_STATUS.store(1, Ordering::Release);
        let tls = access.block().ok_or_else(|| {
            CONTEXT_STATUS.store(2, Ordering::Release);
            "Title TLS block unavailable on current game thread."
        })?;
        let previous = safe_read::<u64>((tls + THREAD_SLOT) as usize)
            .ok_or("Title TLS current script slot unreadable.")?;
        let local: Vec<LocalInstance> = (0..6).filter_map(|i| local_instance(base, tls, i)).collect();

        if previous != 0 {
            let selected = local.iter().find(|i| i.thread == previous).copied().ok_or_else(|| {
                CONTEXT_STATUS.store(9, Ordering::Release);
                "Active script is not a validated local Story Mode instance."
            })?;
            CONTEXT_STATUS.store(4, Ordering::Release);
            return Ok(Self { base, tls, local: selected, _scope: None });
        }

        // Only use a script instance that belongs to the calling thread. Never
        // scan global script threads or write the TLS slot manually.
        let Some(selected) = local.iter().find(|i| i.state == 2).copied() else {
            CONTEXT_STATUS.store(3, Ordering::Release);
            tracing::warn!(?access, valid_local = local.len(), "No idle local story instance; a script tick integration is required");
            return Err("No idle local story instance on main hook; script tick hook needed.");
        };
        let enter: extern "system" fn(u64, u64, *mut ScopeBuffer, bool, u32) =
            unsafe { std::mem::transmute((base + SCOPE_ENTER_RVA) as usize) };
        let leave: extern "system" fn(*mut ScopeBuffer) =
            unsafe { std::mem::transmute((base + SCOPE_LEAVE_RVA) as usize) };
        let mut scope = OwnedScope {
            leave, buffer: Box::new(ScopeBuffer([0;0x80])), tls,
            thread: selected.thread, previous,
        };
        enter(selected.instance, selected.thread, &mut *scope.buffer, true, selected.id);
        // Keep the scope storage at a stable address until leave has run.
        let context = Self { base, tls, local: selected, _scope: Some(scope) };
        if !context.is_current() {
            CONTEXT_BROKEN.store(true, Ordering::Release);
            CONTEXT_STATUS.store(7, Ordering::Release);
            return Err("Engine scope failed to activate validated story thread; restart game.");
        }
        CONTEXT_STATUS.store(5, Ordering::Release);
        tracing::debug!(slot = selected.slot, id = selected.id, ?access, "Fitness native using local engine script scope");
        Ok(context)
    }

    fn is_current(&self) -> bool {
        safe_read::<u64>((self.tls + THREAD_SLOT) as usize) == Some(self.local.thread)
            && local_instance(self.base, self.tls, self.local.slot).is_some_and(|x| {
                x.instance == self.local.instance && x.thread == self.local.thread && x.id == self.local.id
            })
    }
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

#[repr(C)]
struct Context {
    args: *mut u64,
    result: *mut u64,
    arg_count: u32,
    return_count: u32,
}
#[repr(align(16))]
struct Aligned<const N: usize>([u64; N]);

struct Session { base: u64, text: CodeRange, script: ScriptContext }
impl Session {
    fn open(base: u64, r: &RvaTable) -> Result<Self, &'static str> {
        if !enabled(r) { return Err("Experimental fitness natives disabled in rvas.json."); }
        if !trainer::known_waypoint_build(base) {
            CONTEXT_STATUS.store(6, Ordering::Release);
            return Err("Experimental native backend: unsupported executable build.");
        }
        let text = text_range(base).ok_or_else(|| {
            CONTEXT_STATUS.store(6, Ordering::Release);
            "Title executable section unavailable."
        })?;
        // Reject an incompatible handler table before scanning the entire executable.
        if stub_hash(base, text, CURRENT_CHAR.0) != Some(CURRENT_CHAR.1) {
            CONTEXT_STATUS.store(8, Ordering::Release);
            return Err("Current-character native hash mismatch; this handler table is not compatible.");
        }
        let script = ScriptContext::open(base, text, r)?;
        Ok(Self { base, text, script })
    }

    fn handler(&self, native: (u64, u64)) -> Result<u64, &'static str> {
        if stub_hash(self.base, self.text, native.0) != Some(native.1) {
            return Err("Native handler hash does not match this executable.");
        }
        Ok(self.base + native.0)
    }

    fn call(&self, native: (u64, u64), args: &[u64], return_count: u32) -> Result<[u64; 4], &'static str> {
        if args.len() > 32 || return_count > 4 || !self.script.is_current() {
            return Err("No validated active script context for native call.");
        }
        let address = self.handler(native)?;
        let mut a = Aligned([0u64; 32]);
        a.0[..args.len()].copy_from_slice(args);
        let mut result = Aligned([u64::MAX; 4]);
        let mut ctx = Context {
            args: a.0.as_mut_ptr(),
            result: if return_count == 0 { std::ptr::null_mut() } else { result.0.as_mut_ptr() },
            arg_count: args.len() as u32, return_count,
        };
        let handler: extern "system" fn(*mut Context) =
            unsafe { std::mem::transmute(address as usize) };
        handler(&mut ctx);
        Ok(result.0)
    }
    fn scalar(&self, native: (u64,u64), args: &[u64]) -> Result<u32, &'static str> {
        let v = self.call(native, args, 1)?[0] as u32;
        if v == u32::MAX { Err("Native returned no usable scalar.") } else { Ok(v) }
    }
    fn character(&self) -> Result<u32, &'static str> {
        let id = self.scalar(CURRENT_CHAR, &[])?;
        if character_name(id) == "Unknown character" { return Err("No supported active Story Mode character."); }
        Ok(id)
    }
    fn ped(&self) -> Result<[u64; 2], &'static str> {
        let _ = self.character()?;
        let ret = self.call(PED_ID, &[], 2)?;
        if (ret[0] == 0 && ret[1] == 0) || ret[..2].contains(&u64::MAX) {
            return Err("Native local player GUID unavailable.");
        }
        Ok([ret[0], ret[1]])
    }
    fn get_stat(&self, character: u32, slot: u32) -> Result<i32, &'static str> {
        Ok(self.scalar(STAT_GET, &[u64::from(character), u64::from(slot)])? as i32)
    }
    fn probe(&self) -> Result<FitnessSnapshot, &'static str> {
        let character = self.character()?;
        let mut current = [0; 3];
        let mut maximum = [0; 3];
        for (i, slot) in RAW_SLOTS.into_iter().enumerate() {
            let v = self.get_stat(character, slot)?;
            let max = self.get_stat(character, slot + 30)?;
            if !(1..=100_000).contains(&max) || !(0..=max).contains(&v) {
                return Err("Fitness candidate slot values/maxima are implausible; mapping not verified.");
            }
            current[i] = v;
            maximum[i] = max;
        }
        if self.character()? != character { return Err("Active character changed during fitness probe."); }
        let s = FitnessSnapshot { character, current, maximum };
        *SNAPSHOT.lock().unwrap_or_else(|e| e.into_inner()) = Some(s);
        tracing::info!(character, ?current, ?maximum, "Fitness candidate slots 0/1/3 and maxima 30/31/33");
        Ok(s)
    }
}

fn progress_target(current: i32, max: i32, full: bool) -> Option<i32> {
    if !(1..=100_000).contains(&max) || !(0..=max).contains(&current) { return None; }
    Some(if full { max } else { (current + (max + 9) / 10).min(max) })
}

pub fn run(base: u64, r: &RvaTable, action: FitnessAction) -> Result<&'static str, &'static str> {
    if matches!(action, FitnessAction::Probe | FitnessAction::Progress { .. }) {
        *SNAPSHOT.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
    let session = Session::open(base, r)?;
    let result = run_action(&session, r, action);
    // Ensure an owned engine scope has been restored BEFORE reporting success.
    drop(session);
    if CONTEXT_BROKEN.load(Ordering::Acquire) {
        *SNAPSHOT.lock().unwrap_or_else(|e| e.into_inner()) = None;
        return Err("Engine script scope restoration failed; restart game.");
    }
    result
}

fn run_action(session: &Session, r: &RvaTable, action: FitnessAction) -> Result<&'static str, &'static str> {
    match action {
        FitnessAction::Probe => {
            session.probe()?;
            Ok("Candidate stat slots read. Compare against the Fitness app before mapping.")
        }
        FitnessAction::Progress { mask, max } => {
            if mask == 0 || mask & !7 != 0 { return Err("Invalid fitness selection."); }
            let _ = session.handler(STAT_SET)?;
            // Preflight every requested mapping before changing any value.
            let mut selected = Vec::new();
            for kind in 0..3 {
                if mask & (1 << kind) != 0 {
                    selected.push(mapped_slot(r, kind).ok_or("Fitness slot mapping not confirmed in rvas.json.")?);
                }
            }
            let s = session.probe()?;
            // Do not display stale pre-write values if a multi-stat operation fails halfway.
            *SNAPSHOT.lock().unwrap_or_else(|e| e.into_inner()) = None;
            for i in selected {
                let slot = RAW_SLOTS[i];
                let target = progress_target(s.current[i], s.maximum[i], max)
                    .ok_or("Invalid fitness progress range.")?;
                if session.character()? != s.character {
                    return Err("Character changed; earlier stat writes may have applied.");
                }
                if session.get_stat(s.character, slot)? != s.current[i]
                    || session.get_stat(s.character, slot + 30)? != s.maximum[i]
                {
                    return Err("Fitness value or maximum changed; refresh probe before retrying.");
                }
                if target != s.current[i] {
                    session.call(STAT_SET, &[u64::from(s.character), u64::from(slot), target as u64], 0)?;
                    if session.get_stat(s.character, slot)? != target {
                        let _ = session.probe();
                        return Err("Stat readback mismatch; earlier writes may have applied.");
                    }
                }
            }
            session.probe()?;
            Ok("Configured stat value(s) verified; check Fitness level and save persistence.")
        }
        FitnessAction::Boost { kind, on } => {
            let native = *BOOSTS.get(usize::from(kind)).ok_or("Invalid buff type.")?;
            let [lo, hi] = session.ped()?;
            session.call(native, &[lo, hi, u64::from(on), 1], 0)?;
            Ok(if on { "Buff enable native issued; verify in-game buff icon." } else { "Buff disable native issued; verify in-game buff icon." })
        }
        FitnessAction::RefillFocus => {
            let [lo, hi] = session.ped()?;
            let old = f32::from_bits(session.scalar(FOCUS_GET, &[lo, hi, 0])?);
            if !(0.0..=1.01).contains(&old) { return Err("Focus meter scale not verified."); }
            if old < 0.99 {
                session.call(FOCUS_SET, &[lo, hi, 0, u64::from(1.0f32.to_bits())], 0)?;
            }
            let new = f32::from_bits(session.scalar(FOCUS_GET, &[lo, hi, 0])?);
            if !(0.99..=1.01).contains(&new) { return Err("Focus meter readback did not reach full."); }
            Ok("Focus meter verified full (slot 0).")
        }
        FitnessAction::SetArmor => {
            if !(1..=1000).contains(&r.fitness_armor_amount) { return Err("Set a verified armor amount in rvas.json first."); }
            let [lo, hi] = session.ped()?;
            session.call(ARMOR_SET, &[lo, hi, r.fitness_armor_amount], 0)?;
            Ok("Armor setter issued; check armor meter/vest in game.")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_context_layout_and_scalar_cells() {
        assert_eq!(std::mem::size_of::<Context>(), 24);
        assert_eq!(std::mem::offset_of!(Context, arg_count), 16);
        assert_eq!(std::mem::offset_of!(Context, return_count), 20);
        assert_eq!(std::mem::align_of::<Aligned<32>>(), 16);
        assert_eq!(std::mem::size_of::<ScopeBuffer>(), 0x80);
        assert_eq!(std::mem::align_of::<ScopeBuffer>(), 16);
    }
    #[test]
    fn fitness_mapping_requires_unique_explicit_candidate() {
        let r = RvaTable { fitness_strength_stat_plus1: 1, fitness_cardio_stat_plus1: 2, fitness_focus_stat_plus1: 4, ..Default::default() };
        assert_eq!(mapped_slot(&r, 0), Some(0));
        assert_eq!(mapped_slot(&r, 2), Some(2));
        let r = RvaTable { fitness_strength_stat_plus1: 1, fitness_cardio_stat_plus1: 1, ..Default::default() };
        assert_eq!(mapped_slot(&r, 0), None);
        assert_eq!(mapped_slot(&r, 1), None);
        assert_eq!(mapped_slot(&r, 2), None);
    }
    #[test]
    fn fitness_progress_is_bounded_by_reported_maximum() {
        assert_eq!(progress_target(5, 100, false), Some(15));
        assert_eq!(progress_target(97, 100, false), Some(100));
        assert_eq!(progress_target(1, 100, true), Some(100));
        assert_eq!(progress_target(101, 100, true), None);
        assert_eq!(progress_target(0, 0, false), None);
    }
    #[test]
    fn character_hash_and_host_tls_instruction() {
        assert_eq!(joaat("player_jason"), 0x072B3FF4);
        assert_eq!(joaat("player_lucia"), 0xD058819F);
        assert_eq!(decode_tls_access(0x20000, &[0x65,0x48,0x8B,0x04,0x25,0x58,0,0,0]), Some(TlsAccess::Hardware));
        let mut patched = [0xE8,0,0,0,0,0x0F,0x1F,0x40,0];
        patched[1..5].copy_from_slice(&0x1000i32.to_le_bytes());
        assert_eq!(decode_tls_access(0x20000, &patched), Some(TlsAccess::HostThunk(0x21005)));
        patched[1..5].copy_from_slice(&(-0x1000i32).to_le_bytes());
        assert_eq!(decode_tls_access(0x20000, &patched), Some(TlsAccess::HostThunk(0x1F005)));
        patched[8] = 0xCC;
        assert_eq!(decode_tls_access(0x20000, &patched), None);
    }
}
