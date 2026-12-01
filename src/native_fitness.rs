//! Offline Scarlett script-native dispatcher and player progress actions.
//! Rust adaptation of the GTAVI Master script UpdateAll dispatcher, attribute
//! synchronization and six-part armor/stamina logic (MIT; see
//! docs/licenses/gta6master-MIT.txt). Source pinned to c274e4d0ee0753a1a52e620675276633a5c7c5b8.
//! https://github.com/oakboat/gta6master
//! No native calls from Menyoo's simulation/render thread and no TLS impersonation.
use crate::trainer::{self, RvaTable, FastSafeReader, safe_read};
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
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
    ProbeFocus,
    ProbeLevels,
    AutoProbe { attributes: bool },
    Progress { mask: u8, max: bool },
    Boost { kind: u8, on: bool },
    AllBuffs { on: bool },
    RefillFocus,
    RefillAllBars,
    RefillStamina,
    ReadStaminaModifiers,
    ApplyStaminaModifiers { depletion: f32, recharge: f32 },
    RestoreStaminaModifiers,
    RefillHealth,
    SetArmor,
    SetSkinModel(SkinTarget),
    GrantCash(i64),
}
// Captured on the simulation thread; checked again against the script player
// before requesting or applying a model. Never reinterpret an engine pointer
// as a script GUID.
#[derive(Clone, Copy, Debug)]
pub struct SkinTarget {
    model: u64,
    restore: bool,
    expected_ptr: u64,
    expected_model: u64,
    local_ped_rva: u64,
    vehicle_rva: u64,
    entity_type_offset: u64,
}

pub const NAMES: [&str; 4] = ["Health Capacity", "Stamina Capacity", "Melee Stamina Capacity", "Focus Capacity"];
pub const LEVEL_NAMES: [&str; 3] = ["Strength", "Cardio", "Focus"];
pub const LEVEL_MAX: [i32; 3] = [4, 3, 3];
// Independent save analysis corroborates currentlevel.(muscle/cardio/focus).
// These are saved stat IDs, not live Physique record addresses.
const LEVEL_KIND: u32 = 0x29BF_0DEE;
const LEVEL_ITEMS: [u32; 3] = [0xBA36_579A, 0x151F_A137, 0xE391_E9E5];
const CHARACTERS: [u32; 2] = [0x2FE5_AF54, 0x257E_5BAC]; // Lucia, Jason
const STAT_SCOPES: [u32; 2] = [0xB363_4B85, 0x2535_0E5C];
const ATTRIBUTE_ITEMS: [u32; 4] = [0x9DCA_FF51, 0xBCE5_4899, 0x5370_CE85, 0x3FCF_821A];
const STAT_KINDS: [u32; 2] = [0xE118_B47E, 0x87F4_1B44];

type Native = (u64, u64);
// Story stat IDs (joaat("lucia"/"jason")) differ from player character model hashes.
const PLAYER_CHARACTER_HASHES: [u32; 2] = [0xD058_819F, 0x072B_3FF4];
const CURRENT_CHAR: Native = (0x044F_EFD0, 0x726F_FB79_50D1_EB82);
const PLAYER_INDEX: Native = (0x0450_1320, 0x26A8_372B_B81C_7A4F);
const PLAYER_CHARACTER: Native = (0x0450_0A90, 0x6BB6_83FC_651C_CE47);
const STAT_GET: Native = (0x04BF_3C60, 0x5BEA_2E0B_9957_1F5A);
const STAT_SET: Native = (0x04BF_8730, 0xC944_1974_E6FA_0BD7);
const SAVE_STAT_GET: Native = (0x0446_3DE0, 0x37FD_10C1_8980_43D5);
const SAVE_STAT_SET: Native = (0x0446_40B0, 0x6A19_A111_5B22_0A20);
const PED_ID: Native = (0x0450_13E0, 0x2DFE_46C8_D8A0_DAA1); // GET_PLAYER_PED(current index)
const EXISTS: Native = (0x03C0_7510, 0xD1F0_E988_2BD4_2914);

// Scarlett handler map (GTAVI Master c274e4d0), names/float arguments
// cross-checked against RAGEngineer/GTAVI-Native-Database natives.txt.
// These are script handlers, never raw internal population-global addresses.
// Experimental script-native model streaming sequence. Handler RVAs are
// from GTAVI Master c274e4d0; signatures cross-checked against RAGEngineer
// natives.txt and modpapi/scripthook-vi trainer.hpp (the setter is a guess).
// Hash verification is necessary, but does not prove the engine ABI.
const SKIN_MODEL_GET: Native = (0x03C0_A460, 0x6DEF_2C9A_2589_560C);
const SKIN_MODEL_VALID: Native = (0x0445_F9B0, 0xF848_F103_C6D3_7271);
const SKIN_MODEL_IS_PED: Native = (0x0446_04E0, 0x292E_8225_3C0F_6216);
const SKIN_MODEL_REQUEST: Native = (0x0446_1060, 0x9DB9_03CF_05D7_01C5);
const SKIN_MODEL_LOADED: Native = (0x0446_95E0, 0x622A_2E49_ED7C_4747);
const SKIN_MODEL_RELEASE: Native = (0x0446_0770, 0xD742_B065_B526_9106);
const SKIN_MODEL_SET: Native = (0x044F_CDC0, 0x895C_EAF9_12BF_C7FF);

const POP_PED: [Native; 2] = [
    (0x04BD_B5E0, 0x5E3F_C767_85AA_9EBC), // scenario peds
    (0x04BD_BD40, 0x1DF5_91DA_54F2_AAC0), // ambient peds
];
const POP_VEH: [Native; 3] = [
    (0x04A9_2990, 0x03D8_4ECC_9F9C_8B14), // traffic
    (0x04A9_0FD0, 0x6F1E_15F3_E06E_2BBB), // random vehicles
    (0x04A9_08C0, 0xC729_E2B5_0120_5689), // parked vehicles
];
// xboxsx-930: IS_SPECIAL_ABILITY_ENABLED(Ped, int slot), 3 argument cells / 1 return.
const FOCUS_ENABLED: Native = (0x0450_3960, 0xA062_B76B_2193_7A68);
const FOCUS_ACTIVE: Native = (0x0450_38E0, 0x8256_9A0F_4E9D_DC34);
const FOCUS_GET: Native = (0x0450_1440, 0xCB46_5154_10D6_6217);
const FOCUS_SET: Native = (0x0450_8320, 0x74C5_D2DA_F356_C98E);
const ARMOR_GET: Native = (0x04BC_B960, 0x8A0D_0444_46E8_FB87);
const ARMOR_MAX: Native = (0x04BC_D1B0, 0x9B2B_5774_6024_69A3);
const ARMOR_SET: Native = (0x04BD_79E0, 0xC335_7AF4_A6E5_DEC9);
const STAMINA_GET: Native = (0x04BC_D8D0, 0x76C5_574A_88A5_E358);
const STAMINA_MAX: Native = (0x04BC_D340, 0x49EC_11AA_34BD_501D);
const STAMINA_SET: Native = (0x04BD_54C0, 0x7640_5DE0_98A9_7F2F);
// GTAVI Master game_features.cpp, pinned MIT upstream; Xbox handler RVAs
// are independently catalogued by rage.tools (see docs/NATIVE_RESEARCH.md).
const STAMINA_MOD_GET: [Native; 2] = [
    (0x04BC_E950, 0xA65F_76A4_7DA0_922A),
    (0x04BC_E9C0, 0x09CB_540F_1897_814D),
];
const STAMINA_MOD_SET: [Native; 2] = [
    (0x04BD_B850, 0x7A27_6DB4_10A5_C2DD),
    (0x04BD_B8B0, 0xC575_4B5B_CBA3_6066),
];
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

#[derive(Clone, Copy, Debug)]
pub struct LevelSnapshot {
    pub character: u32,
    pub levels: [Option<i32>; 3],
}
static LEVEL_SNAPSHOT: Mutex<Option<LevelSnapshot>> = Mutex::new(None);

#[derive(Clone, Copy, Debug, Default)]
pub struct FocusSlotSnapshot {
    pub enabled: Option<bool>,
    pub active: Option<bool>,
    pub meter: Option<f32>,
}
#[derive(Clone, Copy, Debug)]
pub struct FocusSnapshot {
    pub character: u32,
    pub slots: [FocusSlotSnapshot; 2],
    pub saved_meter: Option<i32>,
}
static FOCUS_SNAPSHOT: Mutex<Option<FocusSnapshot>> = Mutex::new(None);

fn clear_diagnostic_snapshots() {
    *SNAPSHOT.lock().unwrap_or_else(|e| e.into_inner()) = None;
    *LEVEL_SNAPSHOT.lock().unwrap_or_else(|e| e.into_inner()) = None;
    *FOCUS_SNAPSHOT.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

pub fn level_snapshot() -> Option<LevelSnapshot> {
    let active = active_character()?;
    LEVEL_SNAPSHOT.try_lock().ok().and_then(|s| *s).filter(|s| s.character == active)
}

pub fn focus_snapshot() -> Option<FocusSnapshot> {
    let active = active_character()?;
    FOCUS_SNAPSHOT.try_lock().ok().and_then(|s| *s).filter(|s| s.character == active)
}
static ACTIVE_PLAYER: Mutex<Option<(u32, Instant)>> = Mutex::new(None);
static AUTO_INSTALL_FAILED: AtomicBool = AtomicBool::new(false);

fn character_from_player_hash(hash: u32) -> Option<u32> {
    PLAYER_CHARACTER_HASHES.iter().position(|&id| id == hash).map(|i| CHARACTERS[i])
}

pub fn active_character() -> Option<u32> {
    ACTIVE_PLAYER.try_lock().ok().and_then(|p| *p)
        .filter(|(_, observed)| observed.elapsed() < Duration::from_secs(5))
        .map(|(id, _)| id)
}

fn observe_character(id: u32) {
    let mut active = ACTIVE_PLAYER.lock().unwrap_or_else(|e| e.into_inner());
    if active.as_ref().map(|(old, _)| *old) != Some(id) {
        clear_diagnostic_snapshots();
    }
    *active = Some((id, Instant::now()));
}

fn clear_observed_character() {
    *ACTIVE_PLAYER.lock().unwrap_or_else(|e| e.into_inner()) = None;
    clear_diagnostic_snapshots();
}
static STATUS: AtomicU8 = AtomicU8::new(0);
static EPOCH: AtomicU64 = AtomicU64::new(1);

// A modifier override is tied to the exact original player GUID and epoch.
// Keep the original values even if a partial setter or restore fails.
#[derive(Clone, Copy)]
struct StaminaOverride {
    base: u64,
    epoch: u64,
    ped: [u64; 2],
    character: u32,
    original: [f32; 2],
    target: [f32; 2],
    last_check: Instant,
}
struct StaminaState {
    saved: Option<StaminaOverride>,
    character: Option<u32>,
    observed: Option<[f32; 2]>,
    status: &'static str,
}
static STAMINA_STATE: Mutex<StaminaState> = Mutex::new(StaminaState {
    saved: None, character: None, observed: None, status: "Not read",
});
// Only true while an override needs idle script-tick monitoring. After a
// failed restoration, retain its record but do not hammer native writes.
static STAMINA_MONITOR: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy)]
pub struct StaminaDiagnostics {
    pub character: Option<u32>,
    pub original: Option<[f32; 2]>,
    pub target: Option<[f32; 2]>,
    pub observed: Option<[f32; 2]>,
    pub status: &'static str,
}
pub fn stamina_diagnostics() -> StaminaDiagnostics {
    let Ok(s) = STAMINA_STATE.try_lock() else {
        return StaminaDiagnostics { character: None, original: None, target: None, observed: None, status: "Updating" };
    };
    StaminaDiagnostics {
        character: s.character,
        original: s.saved.map(|r| r.original),
        target: s.saved.map(|r| r.target),
        observed: s.observed,
        status: s.status,
    }
}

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
    let active = active_character()?;
    SNAPSHOT.try_lock().ok().and_then(|s| *s).filter(|s| s.character == active)
}
pub fn enabled(r: &RvaTable) -> bool { r.experimental_fitness_native == 1 }

pub fn population_enabled(r: &RvaTable) -> bool { r.experimental_population_native == 1 }

pub fn skin_enabled(r: &RvaTable) -> bool { r.experimental_skin_native == 1 }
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

// For newly mapped internal functions: the title must match and the RVA
// must belong to executable title code. This is not a signature/ABI proof.
pub(crate) fn checked_internal_rva(base: u64, rva: u64) -> Option<usize> {
    if rva == 0 || !trainer::known_waypoint_build(base) || !text_range(base)?.contains(rva, 1) {
        return None;
    }
    let address = base.checked_add(rva)?;
    executable_address(address).then_some(address as usize)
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
struct Request {
    base: u64,
    action: FitnessAction,
    epoch: u64,
    queued: Instant,
    cash: Option<CashTransaction>,
    skin: Option<SkinProgress>,
}

#[derive(Clone, Copy)]
struct SkinProgress {
    index: u32,
    character: u32,
    ped: [u64; 2],
    issued: bool,
}

#[derive(Clone, Copy)]
struct SkinOriginal {
    base: u64,
    index: u32,
    character: u32,
    model: u64,
    last_target: u64,
}
static SKIN_ORIGINAL: Mutex<Option<SkinOriginal>> = Mutex::new(None);
// A stream reference can outlive a timed-out/cancelled mailbox job. Only the
// script detour releases it; no native calls from the UI or simulation thread.
static SKIN_STREAM: Mutex<Option<(u64, u64)>> = Mutex::new(None);
static SKIN_STREAM_PENDING: AtomicBool = AtomicBool::new(false);
static SKIN_JOB_ACTIVE: AtomicBool = AtomicBool::new(false);

pub fn skin_busy() -> bool {
    SKIN_JOB_ACTIVE.load(Ordering::Acquire) || SKIN_STREAM_PENDING.load(Ordering::Acquire)
}

pub(crate) fn native_original_skin() -> u64 {
    SKIN_ORIGINAL.lock().unwrap_or_else(|e| e.into_inner()).map_or(0, |s| s.model)
}

fn finish_skin_job() { SKIN_JOB_ACTIVE.store(false, Ordering::Release); }

static REQUEST: Mutex<Option<Request>> = Mutex::new(None);
// Published while holding REQUEST. The permanent detour can skip the mutex
// when idle, without bypassing the epoch check or a queued cash transaction.
static REQUEST_PENDING: AtomicBool = AtomicBool::new(false);
static CASH_ACTIVE: AtomicBool = AtomicBool::new(false);
static CASH_COOLDOWN: Mutex<Option<Instant>> = Mutex::new(None);

// The periodic service has no request-mailbox entry. Only the script detour
// executes it, on idle ticks, under the same exclusion lock as explicit jobs.
static PERIODIC_BASE: AtomicU64 = AtomicU64::new(0);
static PERIODIC_EPOCH: AtomicU64 = AtomicU64::new(0);
static POPULATION_BASE: AtomicU64 = AtomicU64::new(0);
static POPULATION_EPOCH: AtomicU64 = AtomicU64::new(0);
struct PopulationState {
    epoch: u64,
    tick: Option<u64>,
    last: Option<Instant>,
    issued: u8,
    failed: u8,
}
static POPULATION: Mutex<PopulationState> = Mutex::new(PopulationState {
    epoch: 0, tick: None, last: None, issued: 0, failed: 0,
});
const PERIODIC_INTERVAL: Duration = Duration::from_millis(500);
struct PeriodicRefillState {
    epoch: u64,
    last: Option<Instant>,
    requested: u8,
    verified: u8,
    status: &'static str,
}
static PERIODIC_REFILL: Mutex<PeriodicRefillState> = Mutex::new(PeriodicRefillState {
    epoch: 0, last: None, requested: 0, verified: 0, status: "Not run",
});

pub(crate) fn configuration_epoch() -> u64 { EPOCH.load(Ordering::Acquire) }

pub(crate) fn prepare_background_services(base: u64, r: &RvaTable, epoch: u64) {
    if epoch != configuration_epoch() || !crate::hook::is_installed()
        || AUTO_INSTALL_FAILED.load(Ordering::Acquire)
    { return; }
    let refill = enabled(r) && crate::hook::active_native_refill_mask() != 0
        && PERIODIC_EPOCH.load(Ordering::Acquire) != epoch;
    let population = population_enabled(r) && crate::hook::active_population_overrides() != (None, None)
        && POPULATION_EPOCH.load(Ordering::Acquire) != epoch;
    if !refill && !population { return; }
    // Installation is performed on the existing main-thread path, never from
    // inside UpdateAll. If the mailbox is occupied, defer to a later tick.
    let Ok(queue) = REQUEST.try_lock() else { return; };
    if queue.is_some() || epoch != configuration_epoch() { return; }
    if let Err(reason) = install_script_hook(base) {
        AUTO_INSTALL_FAILED.store(true, Ordering::Release);
        STATUS.store(7, Ordering::Release);
        tracing::warn!(reason, "Background native service hook unavailable");
        return;
    }
    if epoch == configuration_epoch() {
        if refill {
            PERIODIC_BASE.store(base, Ordering::Relaxed);
            PERIODIC_EPOCH.store(epoch, Ordering::Release);
        }
        if population {
            POPULATION_BASE.store(base, Ordering::Relaxed);
            POPULATION_EPOCH.store(epoch, Ordering::Release);
        }
    }
}

pub fn population_status() -> String {
    if !crate::hook::is_installed() { return "Main hook off".into(); }
    if crate::hook::active_population_overrides() == (None, None) { return "Default density".into(); }
    let epoch = configuration_epoch();
    if POPULATION_EPOCH.load(Ordering::Acquire) != epoch {
        return if AUTO_INSTALL_FAILED.load(Ordering::Acquire) {
            "Native hook unavailable".into()
        } else { "Waiting for script hook".into() };
    }
    let Ok(state) = POPULATION.try_lock() else { return "Updating".into(); };
    if state.epoch != epoch || state.last.is_none_or(|t| t.elapsed() > Duration::from_secs(2)) {
        return "Waiting for idle script tick".into();
    }
    format!("Issued 0x{:02X}; unavailable 0x{:02X}", state.issued, state.failed)
}

pub fn periodic_refill_status() -> String {
    if !crate::hook::is_installed() || crate::hook::active_native_refill_mask() == 0 {
        return "Off".into();
    }
    let epoch = configuration_epoch();
    if PERIODIC_EPOCH.load(Ordering::Acquire) != epoch {
        return if AUTO_INSTALL_FAILED.load(Ordering::Acquire) {
            "Hook unavailable; try manual refill or reload".into()
        } else { "Waiting for script hook".into() };
    }
    let Ok(state) = PERIODIC_REFILL.try_lock() else { return "Updating".into(); };
    if state.epoch != epoch || state.last.is_none_or(|t| t.elapsed() > Duration::from_secs(3)) {
        return "Waiting for idle script tick".into();
    }
    format!("{} (0x{:02X}/0x{:02X})", state.status, state.verified, state.requested)
}


#[derive(Clone, Copy)]
pub struct CashDiagnostics {
    pub status: &'static str,
    pub transaction: Option<u32>,
    pub expected: Option<i64>,
    pub observed: Option<i64>,
}
impl CashDiagnostics {
    const fn new(status: &'static str) -> Self {
        Self { status, transaction: None, expected: None, observed: None }
    }
}
static CASH_DIAG: Mutex<CashDiagnostics> = Mutex::new(CashDiagnostics::new("Not requested"));

pub fn cash_diagnostics() -> CashDiagnostics {
    CASH_DIAG.try_lock().map(|d| *d).unwrap_or(CashDiagnostics::new("Updating"))
}

fn cash_status(status: &'static str) {
    CASH_DIAG.lock().unwrap_or_else(|e| e.into_inner()).status = status;
}

fn cash_readback(expected: i64, observed: i64, transaction: Option<u32>) {
    let mut d = CASH_DIAG.lock().unwrap_or_else(|e| e.into_inner());
    d.expected = Some(expected);
    d.observed = Some(observed);
    d.transaction = transaction;
}

pub fn cash_busy() -> bool {
    CASH_ACTIVE.load(Ordering::Acquire)
        || CASH_COOLDOWN.lock().unwrap_or_else(|e| e.into_inner()).is_some_and(|until| Instant::now() < until)
}

fn finish_cash(uncertain: bool) {
    if uncertain {
        *CASH_COOLDOWN.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(Instant::now() + Duration::from_secs(10));
    }
    CASH_ACTIVE.store(false, Ordering::Release);
}

fn notify(action: FitnessAction, message: &'static str, success: bool) {
    let feature = if matches!(action, FitnessAction::GrantCash(_)) {
        cash_status(message);
        tracing::info!(success, result = message, "Cash transaction result");
        "Cash Transaction"
    } else if matches!(action, FitnessAction::SetSkinModel(_)) {
        tracing::info!(success, result = message, "Native skin swap result");
        "Skin Changer"
    } else { "Fitness / Buffs" };
    crate::hook::report_trainer_notice(feature, message, success);
}

pub(crate) fn report_submit_error(action: FitnessAction, reason: &'static str) {
    if matches!(action, FitnessAction::AutoProbe { .. }) {
        tracing::debug!(reason, "Automatic character read deferred");
    } else if matches!(action, FitnessAction::GrantCash(_)) && cash_busy() {
        // Preserve the actual in-flight job's diagnostics if a second click is rejected.
        crate::hook::report_trainer_notice("Cash Transaction", reason, false);
    } else {
        notify(action, reason, false);
    }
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
    PERIODIC_EPOCH.store(0, Ordering::Release);
    POPULATION_EPOCH.store(0, Ordering::Release);
    if let Ok(mut q) = REQUEST.try_lock() {
        if q.take().is_some_and(|job| matches!(job.action, FitnessAction::SetSkinModel(_))) {
            finish_skin_job();
        }
        REQUEST_PENDING.store(false, Ordering::Release);
    }
    if CASH_ACTIVE.load(Ordering::Acquire) {
        // An accepted engine reward cannot be revoked. Do not immediately allow
        // another cash write while a cancelled transaction may still complete.
        cash_status("Cancelled; inspect balance before another grant.");
        finish_cash(true);
    }
    clear_observed_character();
    AUTO_INSTALL_FAILED.store(false, Ordering::Release);
    STATUS.store(8, Ordering::Release);
}

pub fn submit(base: u64, r: &RvaTable, action: FitnessAction) -> Result<(), &'static str> {
    let skin = matches!(action, FitnessAction::SetSkinModel(_));
    if skin {
        if !skin_enabled(r) { return Err("Enable experimental_skin_native for the experimental model path."); }
    } else if !enabled(r) { return Err("Experimental native backend disabled in rvas.json."); }
    let automatic = matches!(action, FitnessAction::AutoProbe { .. });
    if skin_busy() {
        if automatic { return Ok(()); }
        return Err("Model swap or streaming cleanup is still pending.");
    }
    if automatic && AUTO_INSTALL_FAILED.load(Ordering::Acquire) { return Ok(()); }
    if let FitnessAction::GrantCash(amount) = action {
        if !(1..=10_000_000).contains(&amount) { return Err("Cash grant must be between 1 and 10,000,000."); }
        if cash_busy() { return Err("A cash transaction is pending or cooling down."); }
    }
    let epoch = EPOCH.load(Ordering::Acquire);
    let mut pending = match REQUEST.try_lock() {
        Ok(q) => q,
        Err(_) if automatic => return Ok(()),
        Err(_) => return Err("Script native dispatcher busy."),
    };
    if skin_busy() {
        if automatic { return Ok(()); }
        return Err("Model swap or streaming cleanup is still pending.");
    }
    if let Some(p) = pending.as_ref().filter(|p| p.epoch == epoch) {
        if automatic { return Ok(()); }
        if !matches!(p.action, FitnessAction::AutoProbe { .. }) {
            return Err("A script-native request is already pending.");
        }
        // Explicit player actions supersede a queued read-only automatic probe.
    }
    if let Err(reason) = install_script_hook(base) {
        STATUS.store(7, Ordering::Release);
        AUTO_INSTALL_FAILED.store(true, Ordering::Release);
        return Err(reason);
    }
    AUTO_INSTALL_FAILED.store(false, Ordering::Release);
    if EPOCH.load(Ordering::Acquire) != epoch { return Err("RVA configuration changed during script hook setup."); }
    if matches!(action, FitnessAction::GrantCash(_)) {
        CASH_ACTIVE.store(true, Ordering::Release);
        *CASH_DIAG.lock().unwrap_or_else(|e| e.into_inner()) = CashDiagnostics::new("Queued for script tick");
    }
    if skin { SKIN_JOB_ACTIVE.store(true, Ordering::Release); }
    *pending = Some(Request { base, action, epoch, queued: Instant::now(), cash: None, skin: None });
    if !automatic { STATUS.store(2, Ordering::Release); }
    REQUEST_PENDING.store(true, Ordering::Release);
    Ok(())
}

pub fn poll_timeout() {
    if !REQUEST_PENDING.load(Ordering::Acquire) { return; }
    if let Ok(mut q) = REQUEST.try_lock()
        && q.as_ref().is_some_and(|r| r.queued.elapsed() >= Duration::from_secs(if r.cash.is_some() { 12 } else { 10 }))
        && let Some(job) = q.take()
    {
        REQUEST_PENDING.store(false, Ordering::Release);
        if matches!(job.action, FitnessAction::AutoProbe { .. }) {
            clear_observed_character();
            return;
        }
        STATUS.store(6, Ordering::Release);
        if matches!(job.action,FitnessAction::GrantCash(_)) {
            finish_cash(job.cash.as_ref().is_some_and(|s| s.attempted));
            notify(job.action,"Cash request timed out; no batch retried. Inspect actual balance.",false);
            let _ = crate::hook::enqueue(crate::hook::MainThreadCmd::RefreshCashBalancesQuiet);
        } else if matches!(job.action, FitnessAction::SetSkinModel(_)) {
            finish_skin_job();
            notify(job.action, "Model swap timed out; inspect active skin. No setter retried.", false);
        } else {
            notify(job.action,"No script UpdateAll tick within 10 seconds; request cancelled.",false);
        }
    }
}

enum Step { Pending, Complete(&'static str) }

extern "system" fn update_detour(collection: *mut c_void) {
    let addr = ORIGINAL_UPDATE.load(Ordering::Acquire);
    if addr == 0 { return; }
    let original: extern "system" fn(*mut c_void) = unsafe { std::mem::transmute(addr) };
    original(collection);
    if !REQUEST_PENDING.load(Ordering::Acquire) {
        if SKIN_STREAM_PENDING.load(Ordering::Acquire) {
            service_skin_stream_cleanup();
        }
        if STAMINA_MONITOR.load(Ordering::Acquire) {
            service_stamina_override();
        }
        if PERIODIC_EPOCH.load(Ordering::Acquire) != 0
            && crate::hook::active_native_refill_mask() != 0
        {
            service_periodic_refills();
        }
        if POPULATION_EPOCH.load(Ordering::Acquire) != 0
            && crate::hook::active_population_overrides() != (None, None)
        {
            service_population();
        }
        return;
    }

    // Reentrant/parallel UpdateAll calls do not drain the same job. No main-hook
    // lock is held, and the engine's original update is always called first.
    let Ok(mut pending) = REQUEST.try_lock() else { return; };
    let Some(mut job) = pending.take() else { return; };
    REQUEST_PENDING.store(false, Ordering::Release);
    let cash = matches!(job.action, FitnessAction::GrantCash(_));
    let skin = matches!(job.action, FitnessAction::SetSkinModel(_));
    if job.epoch != EPOCH.load(Ordering::Acquire) {
        if cash { finish_cash(job.cash.as_ref().is_some_and(|s| s.attempted)); }
        if skin { finish_skin_job(); }
        return;
    }
    if let FitnessAction::AutoProbe { attributes } = job.action {
        if job.queued.elapsed() < Duration::from_secs(10) {
            let result = Session::open(job.base).and_then(|s| {
                s.ped()?;
                if attributes {
                    if let Err(reason) = s.active_index().and_then(|index| s.probe(index)) {
                        // An unavailable rank must not hide an independently validated protagonist.
                        *SNAPSHOT.lock().unwrap_or_else(|e| e.into_inner()) = None;
                        tracing::debug!(reason, "Automatic attribute read unavailable");
                    }
                }
                Ok(())
            });
            if result.is_err() || EPOCH.load(Ordering::Acquire) != job.epoch {
                clear_observed_character();
            }
            if let Err(reason) = result { tracing::debug!(reason, "Automatic character read unavailable"); }
        }
        return;
    }
    if job.cash.is_none() && job.queued.elapsed() >= Duration::from_secs(10) {
        STATUS.store(6, Ordering::Release);
        if cash { finish_cash(false); }
        if skin { finish_skin_job(); }
        notify(job.action, if skin {
            "Model swap timed out; inspect active skin. No setter retried."
        } else { "Script request timed out; no pending batch retried." }, false);
        return;
    }
    STATUS.store(3, Ordering::Release);
    let result = Session::open(job.base).and_then(|s| {
        if let FitnessAction::GrantCash(amount) = job.action {
            tick_cash(&s,&mut job,amount)
        } else if let FitnessAction::SetSkinModel(target) = job.action {
            tick_skin(&s, &mut job, target)
        } else {
            run_action(&s,job.action,job.epoch).map(Step::Complete)
        }
    });
    if EPOCH.load(Ordering::Acquire) != job.epoch {
        if cash { finish_cash(job.cash.as_ref().is_some_and(|s| s.attempted)); }
        if skin { finish_skin_job(); }
        clear_observed_character();
        STATUS.store(8, Ordering::Release);
        return;
    }
    match result {
        Ok(Step::Pending) => {
            STATUS.store(2, Ordering::Release);
            *pending = Some(job);
            REQUEST_PENDING.store(true, Ordering::Release);
        }
        Ok(Step::Complete(message)) => {
            if skin { finish_skin_job(); }
            if cash {
                finish_cash(false);
                // Balance UI remains on the existing main-thread read path.
                let _ = crate::hook::enqueue(crate::hook::MainThreadCmd::RefreshCashBalancesQuiet);
            }
            STATUS.store(4, Ordering::Release);
            notify(job.action,message,true);
        }
        Err(reason) => {
            if skin { finish_skin_job(); }
            if cash {
                finish_cash(job.cash.as_ref().is_some_and(|s| s.attempted));
                let _ = crate::hook::enqueue(crate::hook::MainThreadCmd::RefreshCashBalancesQuiet);
            }
            STATUS.store(5, Ordering::Release);
            notify(job.action,reason,false);
        }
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
    fn active_player(&self) -> Result<(u32, u32), &'static str> {
        let index = self.scalar(PLAYER_INDEX, &[])?;
        let hash = self.scalar(PLAYER_CHARACTER, &[u64::from(index)])?;
        let character = character_from_player_hash(hash).ok_or("No supported active Story Mode character.")?;
        let current = self.scalar(CURRENT_CHAR, &[])?;
        if current != character {
            return Err("Active player character is changing or does not match story stat ID.");
        }
        Ok((index, character))
    }
    fn character(&self) -> Result<u32, &'static str> {
        self.active_player().map(|(_, id)| id)
    }
    fn ped_for_index(&self, index: u32) -> Result<[u64;2], &'static str> {
        let ret = self.call(PED_ID, &[u64::from(index)], 2)?;
        let ped = [ret[0],ret[1]];
        if ped == [0,0] || ped.contains(&u64::MAX) || !self.flag(EXISTS,&ped)? {
            return Err("Local player GUID is unavailable.");
        }
        Ok(ped)
    }
    fn ped(&self) -> Result<[u64;2], &'static str> {
        let (index, character) = self.active_player()?;
        let ped = self.ped_for_index(index)?;
        observe_character(character);
        Ok(ped)
    }
    fn active_index(&self) -> Result<usize, &'static str> {
        let active = self.character()?;
        CHARACTERS.iter().position(|&id| id == active).ok_or("Unknown current character.")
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
        tracing::debug!(character, ?current, ?paired, "GTAVI Master attribute slots 0..3 / 30..33");
        Ok(result)
    }
}

#[repr(C, align(16))]
struct StatId { kind: u32, item: u32, scope: u32, index: i32 }

// Use the same validated StatId ABI already used for capacity readback.
// Missing or out-of-range persistent level values remain unknown; no writes.
fn read_fitness_levels(session: &Session) -> Result<(), &'static str> {
    *LEVEL_SNAPSHOT.lock().unwrap_or_else(|e| e.into_inner()) = None;
    let index = session.active_index()?;
    let character = CHARACTERS[index];
    session.preflight(&[SAVE_STAT_GET])?;
    let mut levels = [None; 3];
    for i in 0..levels.len() {
        let id = StatId { kind: LEVEL_KIND, item: LEVEL_ITEMS[i], scope: STAT_SCOPES[index], index: -1 };
        let mut value = i32::MIN;
        if session.flag(SAVE_STAT_GET, &[&id as *const StatId as u64, &mut value as *mut i32 as u64]).unwrap_or(false)
            && (0..=LEVEL_MAX[i]).contains(&value)
        {
            levels[i] = Some(value);
        }
    }
    if session.character()? != character {
        return Err("Active character changed during level read.");
    }
    tracing::info!(character, ?levels, "Saved Fitness currentlevel stats (not live physique)");
    *LEVEL_SNAPSHOT.lock().unwrap_or_else(|e| e.into_inner()) = Some(LevelSnapshot { character, levels });
    if levels.iter().all(Option::is_none) { return Err("Saved Fitness level stats unavailable."); }
    Ok(())
}

fn probe_focus(session: &Session, ped: [u64; 2]) -> Result<(), &'static str> {
    *FOCUS_SNAPSHOT.lock().unwrap_or_else(|e| e.into_inner()) = None;
    let character = session.character()?;
    let [lo, hi] = ped;
    let mut slots = [FocusSlotSnapshot::default(); 2];
    for (i, slot) in FOCUS_SLOTS.into_iter().enumerate() {
        let args = [lo, hi, slot];
        let enabled = session.flag(FOCUS_ENABLED, &args).ok();
        let active = session.flag(FOCUS_ACTIVE, &args).ok();
        // Disabled/inactive slots may not own a live meter object.
        let meter = if enabled == Some(true) || active == Some(true) {
            session.float(FOCUS_GET, &args).ok()
        } else { None };
        slots[i] = FocusSlotSnapshot { enabled, active, meter };
    }
    let saved_meter = session.get_rank(character, 24).ok();
    if session.character()? != character || session.ped()? != ped {
        return Err("Active character changed during Focus probe.");
    }
    tracing::info!(character, ?slots, ?saved_meter, "Focus read-only diagnostics");
    *FOCUS_SNAPSHOT.lock().unwrap_or_else(|e| e.into_inner()) = Some(FocusSnapshot { character, slots, saved_meter });
    if slots.iter().all(|slot| slot.enabled.is_none() && slot.active.is_none()) && saved_meter.is_none() {
        return Err("Focus diagnostics unavailable.");
    }
    Ok(())
}

fn progress_target(current: i32, paired: i32, max: bool) -> Option<i32> {
    if !(0..=100).contains(&current) || !(0..=100).contains(&paired) { return None; }
    Some(if max { 100 } else { (current.max(paired)+10).min(100) })
}

fn apply_attributes(session: &Session, mask: u8, max: bool) -> Result<&'static str,&'static str> {
    if mask == 0 || mask & !0xF != 0 { return Err("Invalid attribute selection."); }
    session.preflight(&[STAT_GET,STAT_SET,SAVE_STAT_SET,SAVE_STAT_GET])?;
    let index = session.active_index()?;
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
        if session.character()? != data.character {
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
    if session.character()? != data.character {
        return Err("Active character changed during attribute update.");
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
            parts.push((part, maximum, actual));
        }
    }
    if parts.is_empty() { return Err("No equipped armor part with a valid capacity; equip a vest first."); }
    for (part, maximum, actual) in parts {
        if actual >= maximum - (maximum * 0.01).max(0.01) { continue; }
        session.call(ARMOR_SET,&[lo,hi,maximum.to_bits() as u64,part],0)?;
        let actual = session.float(ARMOR_GET,&[lo,hi,part])?;
        if actual < maximum - (maximum * 0.01).max(0.01) {
            return Err("Armor part readback failed; earlier parts may have refilled.");
        }
    }
    Ok("Equipped armor parts refilled and verified.")
}

// Script call sites use ability slots 0 and 1. Do not iterate unknown slots
// or enable locked abilities just to fill a meter.
const FOCUS_SLOTS: [u64; 2] = [0, 1];

fn normalized_focus(value: f32) -> bool {
    (0.0..=1.01).contains(&value)
}

fn focus_full(value: f32) -> bool {
    (0.99..=1.01).contains(&value)
}

fn refill_focus(session: &Session, ped: [u64; 2], quiet: bool) -> Result<&'static str, &'static str> {
    session.preflight(&[FOCUS_ENABLED, FOCUS_GET, FOCUS_SET])?;
    let [lo, hi] = ped;
    let mut before = [None; FOCUS_SLOTS.len()];
    // Read every supported enabled slot before writing any meter.
    for (i, slot) in FOCUS_SLOTS.into_iter().enumerate() {
        let enabled = session.flag(FOCUS_ENABLED, &[lo, hi, slot])?;
        if enabled {
            let value = session.float(FOCUS_GET, &[lo, hi, slot])?;
            if !quiet { tracing::info!(slot, value, "Focus meter before refill"); }
            if !normalized_focus(value) {
                return Err("Focus meter scale not verified; see log.");
            }
            before[i] = Some(value);
        } else {
            if !quiet { tracing::info!(slot, "Focus ability slot disabled; skipped"); }
        }
    }
    if before.iter().all(Option::is_none) {
        return Err("No enabled Focus ability in slot 0 or 1. Check gameplay state.");
    }

    let mut changed = false;
    let mut verified = true;
    for (slot, value) in FOCUS_SLOTS.into_iter().zip(before) {
        let Some(value) = value else { continue; };
        if !focus_full(value) {
            session.call(FOCUS_SET, &[lo, hi, slot, 1.0f32.to_bits() as u64], 0)?;
            changed = true;
        }
        let actual = if focus_full(value) { value } else {
            session.float(FOCUS_GET, &[lo, hi, slot])?
        };
        if !quiet { tracing::info!(slot, before = value, after = actual, "Focus meter refill readback"); }
        verified &= focus_full(actual);
    }
    if !verified {
        return Err("Focus readback mismatch; see slot values in log. Other slots may be full.");
    }
    Ok(if changed {
        "Enabled Focus meter(s) verified full."
    } else {
        "Enabled Focus meter(s) already full; check ability HUD."
    })
}

fn set_buffs(session: &Session, ped: [u64; 2], natives: &[Native], on: bool)
    -> Result<(), &'static str>
{
    // One dispatcher job; preflight every requested handler before the first
    // write. Never enqueue three jobs into the one-request script mailbox.
    session.preflight(natives)?;
    let [lo, hi] = ped;
    for (index, &native) in natives.iter().enumerate() {
        if let Err(reason) = session.call(native, &[lo, hi, u64::from(on), 1], 0) {
            tracing::warn!(index, on, reason, "Buff dispatch failed");
            return Err(if index == 0 { reason } else {
                "Partial buff dispatch; earlier native calls may have applied."
            });
        }
        tracing::info!(rva = native.0, on, "Buff native call issued");
    }
    Ok(())
}

fn requested_stamina_pair(values: [f32; 2]) -> bool {
    values.into_iter().all(|v| (0.0..=5.0).contains(&v))
}

fn readable_stamina_pair(values: [f32; 2]) -> bool {
    // Refuse nonsensical or extreme originals rather than restore a guessed 1.0.
    values.into_iter().all(|v| (0.0..=100.0).contains(&v))
}

fn same_stamina_pair(a: [f32; 2], b: [f32; 2]) -> bool {
    a.into_iter().zip(b).all(|(x, y)| (x - y).abs() <= 0.001)
}

fn read_stamina_modifiers(session: &Session, ped: [u64; 2]) -> Result<[f32; 2], &'static str> {
    session.preflight(&STAMINA_MOD_GET)?;
    let values = [session.float(STAMINA_MOD_GET[0], &ped)?, session.float(STAMINA_MOD_GET[1], &ped)?];
    if !readable_stamina_pair(values) { return Err("Stamina multiplier values outside supported range."); }
    Ok(values)
}

fn write_stamina_modifiers(session: &Session, ped: [u64; 2], values: [f32; 2]) -> Result<[f32; 2], &'static str> {
    if !readable_stamina_pair(values) { return Err("Invalid stamina multiplier values."); }
    session.preflight(&[EXISTS])?;
    session.preflight(&STAMINA_MOD_GET)?;
    session.preflight(&STAMINA_MOD_SET)?;
    if !session.flag(EXISTS, &ped)? { return Err("Original stamina target no longer exists."); }
    let [lo, hi] = ped;
    for (native, value) in STAMINA_MOD_SET.into_iter().zip(values) {
        session.call(native, &[lo, hi, value.to_bits() as u64], 0)?;
    }
    let actual = read_stamina_modifiers(session, ped)?;
    tracing::info!(?values, ?actual, "Stamina multiplier readback");
    if !same_stamina_pair(actual, values) { return Err("Stamina multiplier readback mismatch."); }
    Ok(actual)
}

fn forget_stamina_override(state: &mut StaminaState) {
    state.saved = None;
    STAMINA_MONITOR.store(false, Ordering::Release);
}

fn restore_stamina_locked(session: &Session, state: &mut StaminaState) -> Result<&'static str, &'static str> {
    let Some(record) = state.saved else {
        return Ok("No recorded stamina override to restore.");
    };
    // Never use an old GUID in a new title image, and never restore to the
    // newly selected protagonist instead of the original target.
    if session.base != record.base {
        state.status = "Title changed; original restoration unavailable.";
        STAMINA_MONITOR.store(false, Ordering::Release);
        return Err(state.status);
    }
    match session.flag(EXISTS, &record.ped) {
        Ok(false) => {
            state.status = "Original ped gone; no restoration write issued.";
            state.observed = None;
            forget_stamina_override(state);
            return Err(state.status);
        }
        Ok(true) => {}
        Err(reason) => {
            state.status = "Original target check failed; restore manually.";
            STAMINA_MONITOR.store(false, Ordering::Release);
            tracing::warn!(reason, "Stamina restoration target validation failed");
            return Err(state.status);
        }
    }
    match write_stamina_modifiers(session, record.ped, record.original) {
        Ok(actual) => {
            state.observed = Some(actual);
            state.status = "Original multipliers restored and verified.";
            forget_stamina_override(state);
            Ok(state.status)
        }
        Err(reason) => {
            state.observed = read_stamina_modifiers(session, record.ped).ok();
            state.status = "Restore failed; original values retained for manual retry.";
            STAMINA_MONITOR.store(false, Ordering::Release);
            tracing::warn!(reason, "Stamina restoration failed");
            Err(state.status)
        }
    }
}

fn restore_stamina(session: &Session) -> Result<&'static str, &'static str> {
    let mut state = STAMINA_STATE.lock().unwrap_or_else(|e| e.into_inner());
    restore_stamina_locked(session, &mut state)
}

fn inspect_stamina(session: &Session, ped: [u64; 2]) -> Result<&'static str, &'static str> {
    let character = session.character()?;
    let actual = read_stamina_modifiers(session, ped)?;
    if session.ped()? != ped || session.character()? != character {
        return Err("Active character changed during stamina read.");
    }
    let mut state = STAMINA_STATE.lock().unwrap_or_else(|e| e.into_inner());
    if state.saved.is_some_and(|r| r.ped != ped || r.character != character || r.base != session.base) {
        return Err("Previous stamina target awaits restoration.");
    }
    state.character = Some(character);
    state.observed = Some(actual);
    if state.saved.is_none() {
        state.status = "Current multipliers read.";
    } else if STAMINA_MONITOR.load(Ordering::Acquire) {
        state.status = if state.saved.is_some_and(|r| same_stamina_pair(actual, r.target)) {
            "Override readback verified."
        } else { "Game changed multipliers; not forced again." };
    }
    Ok("Current stamina multipliers read.")
}

fn apply_stamina_modifiers(session: &Session, ped: [u64; 2], target: [f32; 2], epoch: u64)
    -> Result<&'static str, &'static str>
{
    if !requested_stamina_pair(target) { return Err("Choose multipliers from 0 to 5."); }
    session.preflight(&STAMINA_MOD_GET)?;
    session.preflight(&STAMINA_MOD_SET)?;
    let character = session.character()?;
    let current = read_stamina_modifiers(session, ped)?;
    if session.ped()? != ped || session.character()? != character || EPOCH.load(Ordering::Acquire) != epoch {
        return Err("Player or configuration changed before stamina apply.");
    }
    let mut state = STAMINA_STATE.lock().unwrap_or_else(|e| e.into_inner());
    let original = if let Some(record) = state.saved {
        if record.base != session.base || record.ped != ped || record.character != character
            || record.epoch != epoch || !STAMINA_MONITOR.load(Ordering::Acquire)
        {
            return Err("Restore the previous stamina target first.");
        }
        // Repeated Apply clicks must never replace the captured originals.
        record.original
    } else { current };
    state.character = Some(character);
    state.observed = Some(current);
    if same_stamina_pair(current, target) && state.saved.is_none() {
        state.status = "Already at requested multipliers; no override needed.";
        return Ok(state.status);
    }
    state.saved = Some(StaminaOverride {
        base: session.base, epoch, ped, character, original, target, last_check: Instant::now(),
    });
    STAMINA_MONITOR.store(true, Ordering::Release);
    state.status = "Applying stamina multipliers";
    match write_stamina_modifiers(session, ped, target) {
        Ok(actual) => {
            state.observed = Some(actual);
            if same_stamina_pair(actual, original) {
                state.status = "Original multipliers verified.";
                forget_stamina_override(&mut state);
            } else {
                state.status = "Override readback verified.";
            }
            Ok(state.status)
        }
        Err(reason) => {
            tracing::warn!(reason, "Stamina apply failed; attempting original-value rollback");
            if restore_stamina_locked(session, &mut state).is_ok() {
                state.status = "Apply failed; original multipliers restored.";
            }
            Err(state.status)
        }
    }
}

// The permanent UpdateAll detour can restore after the main hook is disabled
// or RVAs are reloaded. Idle-only service avoids changing cash job scheduling.
// No periodic setter calls while a target is unchanged; do not fight scripts.
fn service_stamina_override() {
    let Ok(queue) = REQUEST.try_lock() else { return; };
    if queue.is_some() { return; }
    let Ok(mut state) = STAMINA_STATE.try_lock() else { return; };
    let Some(mut record) = state.saved else {
        STAMINA_MONITOR.store(false, Ordering::Release);
        return;
    };
    if record.last_check.elapsed() < Duration::from_millis(750) { return; }
    record.last_check = Instant::now();
    state.saved = Some(record);
    let Ok(session) = Session::open(record.base) else {
        state.status = "Title validation failed; restore manually after reload.";
        STAMINA_MONITOR.store(false, Ordering::Release);
        return;
    };
    let stale_epoch = record.epoch != EPOCH.load(Ordering::Acquire);
    let needs_restore = if stale_epoch {
        true
    } else {
        match session.ped().and_then(|ped| session.character().map(|id| (ped, id))) {
            Ok((ped, id)) => ped != record.ped || id != record.character,
            Err(_) => {
                // During loading, defer modifier reads unless the current
                // target is positively resolved. A gone original is handled
                // by the restore path, which performs no write in that case.
                if matches!(session.flag(EXISTS, &record.ped), Ok(false)) {
                    true
                } else {
                    state.observed = None;
                    state.status = "Waiting for a valid current player.";
                    return;
                }
            }
        }
    };
    if needs_restore {
        let result = restore_stamina_locked(&session, &mut state);
        drop(state);
        crate::hook::report_trainer_notice("Stamina Modifiers", match result { Ok(message) | Err(message) => message }, result.is_ok());
        return;
    }
    match read_stamina_modifiers(&session, record.ped) {
        Ok(actual) => {
            state.observed = Some(actual);
            state.status = if same_stamina_pair(actual, record.target) {
                "Override readback verified."
            } else { "Game changed multipliers; not forced again." };
        }
        Err(_) => {
            state.observed = None;
            state.status = "Current multiplier readback unavailable.";
        }
    }
}

fn refill_health(session: &Session, ped: [u64; 2]) -> Result<&'static str, &'static str> {
    session.preflight(&[HEALTH_GET, HEALTH_MAX, HEALTH_SET])?;
    let max = session.scalar(HEALTH_MAX, &ped)? as i32;
    if !(1..=1_000_000).contains(&max) { return Err("Player max health unavailable."); }
    let current = session.scalar(HEALTH_GET, &ped)? as i32;
    if current <= 0 { return Err("Player dead or health unavailable; no resurrection attempted."); }
    if current < max {
        let [lo, hi] = ped;
        session.call(HEALTH_SET, &[lo, hi, max as u64, 0, 0, 0, 0], 0)?;
        if (session.scalar(HEALTH_GET, &ped)? as i32) < max {
            return Err("Health readback did not reach maximum.");
        }
    }
    Ok("Health refill verified.")
}

fn refill_stamina(session: &Session, ped: [u64; 2]) -> Result<&'static str, &'static str> {
    session.preflight(&[STAMINA_GET, STAMINA_MAX, STAMINA_SET])?;
    let max = session.float(STAMINA_MAX, &ped)?;
    if max <= 0.0 || max > 100_000.0 { return Err("Stamina maximum unavailable."); }
    let current = session.float(STAMINA_GET, &ped)?;
    if current < 0.0 { return Err("Stamina readback unavailable."); }
    if current < max * 0.98 {
        let [lo, hi] = ped;
        session.call(STAMINA_SET, &[lo, hi, 1.0f32.to_bits() as u64], 0)?;
        if session.float(STAMINA_GET, &ped)? < max * 0.98 {
            return Err("Stamina readback did not reach full.");
        }
    }
    Ok("Stamina refill verified.")
}

// Independent resource actions: a missing armor vest or locked Focus must not
// prevent Health/Stamina from being refilled. Only verified bits are reported.
fn refill_bar_group(session: &Session, ped: [u64; 2], requested: u8, epoch: u64, periodic: bool) -> u8 {
    use crate::hook::{REFILL_HEALTH, REFILL_STAMINA, REFILL_ARMOR, REFILL_FOCUS};
    let mut verified = 0;
    for flag in [REFILL_HEALTH, REFILL_STAMINA, REFILL_ARMOR, REFILL_FOCUS] {
        if requested & flag == 0 { continue; }
        if epoch != configuration_epoch() || !crate::hook::is_installed()
            || session.ped() != Ok(ped)
        { break; }
        if periodic && crate::hook::active_native_refill_mask() & flag == 0 { continue; }
        let result = match flag {
            REFILL_HEALTH => refill_health(session, ped),
            REFILL_STAMINA => refill_stamina(session, ped),
            REFILL_ARMOR => refill_armor(session, ped),
            REFILL_FOCUS => refill_focus(session, ped, periodic),
            _ => continue,
        };
        if result.is_ok() { verified |= flag; }
        if !periodic {
            tracing::info!(flag, ?result, "Combined native refill resource result");
        } else if let Err(reason) = result {
            tracing::debug!(flag, reason, "Periodic resource not verified");
        }
    }
    verified
}

// Density natives are frame-local: issue at most once per observed simulation
// tick, never enqueue periodic jobs, and defer while a manual or cash job owns
// the dispatcher. Existing mapped density globals remain the primary path.
fn service_population() {
    let epoch = configuration_epoch();
    if POPULATION_EPOCH.load(Ordering::Acquire) != epoch || !crate::hook::is_installed() { return; }
    let Ok(queue) = REQUEST.try_lock() else { return; };
    if queue.is_some() || cash_busy() { return; }
    let Ok(mut state) = POPULATION.try_lock() else { return; };
    let tick = crate::hook::tick_count();
    if state.epoch != epoch {
        *state = PopulationState { epoch, tick: None, last: None, issued: 0, failed: 0 };
    }
    if state.tick == Some(tick) { return; }
    state.tick = Some(tick);
    state.last = Some(Instant::now());
    let mut issued = 0u8;
    let old_failed = state.failed;
    let base = POPULATION_BASE.load(Ordering::Relaxed);
    let Ok(session) = Session::open(base) else { state.issued = 0; return; };
    for (flag, natives, value) in [
        (1u8, &POP_PED[..], crate::hook::active_population_overrides().0),
        (2u8, &POP_VEH[..], crate::hook::active_population_overrides().1),
    ] {
        let Some(value) = value else { continue; };
        if state.failed & flag != 0 { continue; }
        if epoch != configuration_epoch() || !crate::hook::is_installed() { break; }
        // Preflight every handler in a group before its first write.
        let result = session.preflight(natives).and_then(|_| {
            for &native in natives {
                if epoch != configuration_epoch() || !crate::hook::is_installed() {
                    return Err("Population service cancelled.");
                }
                session.call(native, &[u64::from(value.to_bits())], 0)?;
            }
            Ok(())
        });
        if result.is_ok() {
            issued |= flag;
        } else if let Err(reason) = result {
            if epoch != configuration_epoch() { return; }
            state.failed |= flag;
            tracing::warn!(flag, reason, "Population native group disabled until RVA reload");
        }
    }
    if epoch != configuration_epoch() { return; }
    if (issued, state.failed) != (state.issued, old_failed) {
        tracing::info!(issued, failed = state.failed, "Population native calls (no readback)");
    }
    state.issued = issued;
}

fn service_periodic_refills() {
    let epoch = configuration_epoch();
    if PERIODIC_EPOCH.load(Ordering::Acquire) != epoch || !crate::hook::is_installed() { return; }
    let mut requested = crate::hook::active_native_refill_mask();
    if requested == 0 { return; }
    // No mailbox reservation and no interaction with the game-owned reward
    // state while explicit work is queued or a cash grant is uncertain.
    let Ok(queue) = REQUEST.try_lock() else { return; };
    if queue.is_some() || cash_busy() { return; }
    let Ok(mut state) = PERIODIC_REFILL.try_lock() else { return; };
    if state.epoch == epoch && state.last.is_some_and(|t| t.elapsed() < PERIODIC_INTERVAL) {
        return;
    }
    // Don't override a captured stamina modifier; its restoration monitor
    // takes priority and still runs when the periodic refill is enabled.
    let stamina_reserved = STAMINA_STATE.try_lock().map(|s| s.saved.is_some()).unwrap_or(true);
    if stamina_reserved { requested &= !crate::hook::REFILL_STAMINA; }
    state.epoch = epoch;
    state.last = Some(Instant::now());
    let base = PERIODIC_BASE.load(Ordering::Relaxed);
    let (verified, status) = if requested == 0 {
        (0, "Stamina modifier active")
    } else {
        match Session::open(base).and_then(|s| s.ped().map(|ped| (s, ped))) {
            Ok((session, ped)) => {
                let verified = refill_bar_group(&session, ped, requested, epoch, true);
                (verified, if verified == requested { "Verified" } else if verified == 0 {
                    "Not verified"
                } else { "Partial" })
            }
            Err(_) => (0, "Waiting for valid player"),
        }
    };
    if epoch != configuration_epoch() { return; }
    if (state.requested, state.verified, state.status) != (requested, verified, status) {
        tracing::info!(requested, verified, status, "Periodic native refill status");
    }
    state.requested = requested;
    state.verified = verified;
    state.status = status;
}

fn raw_skin_model(base: u64, local_ped_rva: u64, entity_type_offset: u64)
    -> Result<(u64, u64), &'static str>
{
    if local_ped_rva == 0 || entity_type_offset == 0 {
        return Err("Local player/model RVAs unavailable.");
    }
    let ped = safe_read::<u64>((base + local_ped_rva) as usize)
        .filter(|&p| p > 0x10000).ok_or("Local ped unavailable.")?;
    if safe_read::<u8>((ped + entity_type_offset) as usize) != Some(3) {
        return Err("Local entity is not a ped.");
    }
    // Same live model-info layout used by the existing RVA skin path.
    let model_info = safe_read::<u64>((ped + 0x20) as usize)
        .filter(|&p| p > 0x10000).ok_or("Local model info unavailable.")?;
    let model = safe_read::<u64>((model_info + 0x60) as usize)
        .filter(|&m| m != 0 && m != u64::MAX).ok_or("Local model hash unavailable.")?;
    Ok((ped, model))
}

fn skin_preconditions(base: u64, vehicle_rva: u64) -> Result<(), &'static str> {
    crate::hook::native_skin_runtime_guard()?;
    if cash_busy() { return Err("Wait for the cash transaction and cooldown."); }
    if STAMINA_STATE.try_lock().map(|s| s.saved.is_some()).unwrap_or(true) {
        return Err("Restore original stamina modifiers before changing skin.");
    }
    if vehicle_rva == 0 { return Err("Current vehicle RVA required for skin swap."); }
    let vehicle = safe_read::<u64>((base + vehicle_rva) as usize)
        .ok_or("Current vehicle state unavailable.")?;
    if vehicle > 0x10000 { return Err("Exit the vehicle before changing skin."); }
    Ok(())
}

pub(crate) fn submit_skin(base: u64, r: &RvaTable, model: u64, restore: bool) -> Result<(), &'static str> {
    if !skin_enabled(r) { return Err("Experimental skin native backend disabled in rvas.json."); }
    if !trainer::known_waypoint_build(base) { return Err("Unsupported Scarlett executable."); }
    if model == 0 || model == u64::MAX { return Err("Invalid target model hash."); }
    skin_preconditions(base, r.current_vehicle)?;
    let (expected_ptr, expected_model) = raw_skin_model(base, r.local_player_ped, r.entity_type)?;
    submit(base, r, FitnessAction::SetSkinModel(SkinTarget {
        model, restore, expected_ptr, expected_model,
        local_ped_rva: r.local_player_ped, vehicle_rva: r.current_vehicle,
        entity_type_offset: r.entity_type,
    }))
}

fn skin_story_context(session: &Session) -> Result<(u32, u32), &'static str> {
    let index = session.scalar(PLAYER_INDEX, &[])?;
    let character = session.scalar(CURRENT_CHAR, &[])?;
    if !CHARACTERS.contains(&character) { return Err("Story protagonist unavailable."); }
    Ok((index, character))
}

fn skin_model_readback(session: &Session, index: u32, target: SkinTarget)
    -> Result<([u64; 2], u64, u64), &'static str>
{
    let ped = session.ped_for_index(index)?;
    let (ptr, raw_model) = raw_skin_model(session.base, target.local_ped_rva, target.entity_type_offset)?;
    let script_model = session.call(SKIN_MODEL_GET, &ped, 1)?[0];
    // Never truncate the live catalog's 64-bit model key to a 32-bit hash.
    if script_model != raw_model { return Err("Script and live model hashes disagree."); }
    Ok((ped, ptr, raw_model))
}

fn confirm_skin_swap(target: SkinTarget) {
    let mut original = SKIN_ORIGINAL.lock().unwrap_or_else(|e| e.into_inner());
    if original.is_some_and(|s| s.model == target.model) { *original = None; }
    drop(original);
    clear_observed_character();
    crate::hook::complete_native_skin_swap(target.model);
}

fn tick_skin(session: &Session, job: &mut Request, target: SkinTarget) -> Result<Step, &'static str> {
    if job.epoch != configuration_epoch() || !crate::hook::is_installed() {
        return Err("Model swap cancelled.");
    }
    if let Some(progress) = job.skin {
        if progress.issued {
            // The setter was already called. Never retry it, even if the
            // engine defers creating the new ped or the result is uncertain.
            let Ok((index, character)) = skin_story_context(session) else { return Ok(Step::Pending); };
            if (index, character) != (progress.index, progress.character) {
                return Err("Story protagonist changed during model swap; original retained.");
            }
            if skin_model_readback(session, index, target).is_ok_and(|(_, _, model)| model == target.model) {
                confirm_skin_swap(target);
                return Ok(Step::Complete("Player model readback verified; wardrobe refresh requested."));
            }
            return Ok(Step::Pending);
        }
        skin_preconditions(session.base, target.vehicle_rva)?;
        if skin_story_context(session)? != (progress.index, progress.character) {
            return Err("Story protagonist changed during streaming; no swap issued.");
        }
        let (ped, ptr, model) = skin_model_readback(session, progress.index, target)?;
        if ped != progress.ped || ptr != target.expected_ptr || model != target.expected_model {
            return Err("Player model changed during streaming; no swap issued.");
        }
        if !session.flag(SKIN_MODEL_LOADED, &[target.model])? { return Ok(Step::Pending); }
        if job.epoch != configuration_epoch() || !crate::hook::is_installed() {
            return Err("Model swap cancelled before setter.");
        }
        // Capture the original before issuing the setter; keep it if the
        // engine accepts the call but verification times out.
        {
            let mut original = SKIN_ORIGINAL.lock().unwrap_or_else(|e| e.into_inner());
            let saved = original.get_or_insert(SkinOriginal {
                base: session.base, index: progress.index, character: progress.character,
                model: target.expected_model, last_target: target.model,
            });
            if (saved.base, saved.index, saved.character) != (session.base, progress.index, progress.character) {
                return Err("Original model belongs to another protagonist.");
            }
            saved.last_target = target.model;
        }
        job.skin = Some(SkinProgress { issued: true, ..progress });
        session.call(SKIN_MODEL_SET, &[u64::from(progress.index), target.model, 0], 0)?;
        clear_observed_character();
        return Ok(Step::Pending);
    }

    skin_preconditions(session.base, target.vehicle_rva)?;
    session.preflight(&[PLAYER_INDEX, PLAYER_CHARACTER, CURRENT_CHAR, PED_ID, EXISTS,
        SKIN_MODEL_GET, SKIN_MODEL_VALID, SKIN_MODEL_IS_PED, SKIN_MODEL_REQUEST,
        SKIN_MODEL_LOADED, SKIN_MODEL_RELEASE, SKIN_MODEL_SET])?;
    let saved = *SKIN_ORIGINAL.lock().unwrap_or_else(|e| e.into_inner());
    let (index, character) = if saved.is_none() {
        // First swap requires both independent protagonist checks.
        session.active_player()?
    } else {
        skin_story_context(session)?
    };
    let (ped, ptr, model) = skin_model_readback(session, index, target)?;
    if ptr != target.expected_ptr || model != target.expected_model {
        return Err("Player changed before model request.");
    }
    if let Some(saved) = saved {
        if (saved.base, saved.index, saved.character) != (session.base, index, character)
            || (model != saved.model && model != saved.last_target)
        {
            return Err("Original model belongs to another character or current skin changed externally.");
        }
        if target.restore && target.model != saved.model {
            return Err("Restore target does not match the saved original model.");
        }
    } else if target.restore {
        return Err("No original native model recorded.");
    }
    if model == target.model {
        confirm_skin_swap(target);
        return Ok(Step::Complete("Requested model already active and verified."));
    }
    if !session.flag(SKIN_MODEL_VALID, &[target.model])?
        || !session.flag(SKIN_MODEL_IS_PED, &[target.model])?
    {
        return Err("Target is not a valid ped model.");
    }
    let mut stream = SKIN_STREAM.lock().unwrap_or_else(|e| e.into_inner());
    if stream.is_some() { return Err("Previous model stream cleanup is pending."); }
    if job.epoch != configuration_epoch() { return Err("Model request cancelled."); }
    session.call(SKIN_MODEL_REQUEST, &[target.model, 0], 0)?;
    *stream = Some((session.base, target.model));
    SKIN_STREAM_PENDING.store(true, Ordering::Release);
    job.skin = Some(SkinProgress { index, character, ped, issued: false });
    Ok(Step::Pending)
}

fn service_skin_stream_cleanup() {
    let Ok(queue) = REQUEST.try_lock() else { return; };
    if queue.is_some() || SKIN_JOB_ACTIVE.load(Ordering::Acquire) { return; }
    let Ok(mut stream) = SKIN_STREAM.try_lock() else { return; };
    if let Some((base, model)) = stream.take() {
        // Attempt exactly one release on the validated script path, including
        // after timeout/cancellation. Do not retry unknown or changed handlers.
        if let Err(reason) = Session::open(base).and_then(|s| s.call(SKIN_MODEL_RELEASE, &[model], 0)) {
            tracing::warn!(model, reason, "Skin stream release not confirmed");
        }
    }
    SKIN_STREAM_PENDING.store(false, Ordering::Release);
}

fn run_action(session: &Session, action: FitnessAction, epoch: u64) -> Result<&'static str,&'static str> {
    // Restore can target the previous validated GUID, even while the new
    // protagonist is loading. All other actions resolve the current ped.
    if matches!(action, FitnessAction::RestoreStaminaModifiers) {
        return restore_stamina(session);
    }
    let ped = session.ped()?;
    match action {
        FitnessAction::Probe => {
            *SNAPSHOT.lock().unwrap_or_else(|e| e.into_inner()) = None;
            session.probe(session.active_index()?)?;
            Ok("Active character's four capacity ranks and paired values read.")
        }
        FitnessAction::ProbeFocus => {
            probe_focus(session, ped)?;
            Ok("Focus slot and saved-meter diagnostics read; inspect menu or log.")
        }
        FitnessAction::ProbeLevels => {
            read_fitness_levels(session)?;
            Ok("Saved Fitness levels read; live physique levels may differ.")
        }
        FitnessAction::AutoProbe { .. } => Err("Automatic read must use the read-only dispatcher."),
        FitnessAction::Progress {mask,max} => apply_attributes(session,mask,max),
        FitnessAction::Boost {kind,on} => {
            let native = *BOOSTS.get(kind as usize).ok_or("Invalid buff type.")?;
            set_buffs(session, ped, &[native], on)?;
            Ok(if on {"Buff native issued; check in-game icon."} else {"Buff removal issued; check in-game icon."})
        }
        FitnessAction::AllBuffs {on} => {
            set_buffs(session, ped, &BOOSTS, on)?;
            Ok(if on {
                "Health, Stamina and Focus buff calls issued; verify HUD icons."
            } else {
                "All three buff removal calls issued; verify HUD icons."
            })
        }
        FitnessAction::RefillFocus => {
            let result = refill_focus(session, ped, false);
            // Preserve the refill result; a read-only diagnostic is independent.
            if let Err(reason) = probe_focus(session, ped) {
                tracing::debug!(reason, "Post-refill Focus diagnostics unavailable");
            }
            result
        }
        FitnessAction::RefillAllBars => {
            let requested = crate::hook::REFILL_NATIVE_BARS;
            let verified = refill_bar_group(session, ped, requested, epoch, false);
            tracing::info!(requested, verified, "Combined native refill mask");
            if let Err(reason) = probe_focus(session, ped) {
                tracing::debug!(reason, "Combined refill Focus diagnostics unavailable");
            }
            if verified == requested {
                Ok("Health, Stamina, equipped Armor and enabled Focus verified.")
            } else if verified != 0 {
                Err("Partial native refill; see per-resource results in log. Armor/Focus may be unavailable.")
            } else {
                Err("No native resource verified; see per-resource results in log.")
            }
        }
        FitnessAction::RefillStamina => refill_stamina(session, ped),
        FitnessAction::ReadStaminaModifiers => inspect_stamina(session, ped),
        FitnessAction::ApplyStaminaModifiers { depletion, recharge } =>
            apply_stamina_modifiers(session, ped, [depletion, recharge], epoch),
        FitnessAction::RestoreStaminaModifiers => restore_stamina(session),
        FitnessAction::RefillHealth => refill_health(session, ped),
        FitnessAction::SetArmor => refill_armor(session,ped),
        FitnessAction::SetSkinModel(_) => Err("Skin request must use the streaming dispatcher."),
        FitnessAction::GrantCash(_) => Err("Cash request must use the transaction dispatcher."),
    }
}

// GTAVI Master reward transaction port. See src/player_progress.cpp at the
// pinned source commit and docs/licenses/gta6master-MIT.txt. The source's
// constructor and submit worker establish a 0x40-byte request and a copied
// reward array; do not confuse this with an ordinary inventory add signature.
const CASH_INVENTORY_GET: u64 = 0x02ED_E700;
const CASH_BALANCE_GET: u64 = 0x00B1_EF00;
const CASH_REWARD_SUBMIT: u64 = 0x01BD_FAB0;
const CASH_REQUEST_VTABLE: u64 = 0x0670_ED20;
const CASH_INVALID_TRANSACTION: u64 = 0x0AB3_CD80;
const CASH_BATCH: i64 = 100_000;
const CASH_MAX: i64 = 2_000_000_000;

#[repr(C)]
struct CashReward { hash: u32, amount: f32, flags: u32 }
#[repr(C)]
struct RewardRequest {
    vtable: u64,
    context: u64,
    kind: u32,
    flags: u32,
    reason: u32,
    reserved: u32,
    capacity: u32,
    count: u32,
    rewards: *const CashReward,
    extra_capacity: u32,
    extra_count: u32,
    extra: *const c_void,
}

struct CashTransaction {
    ped: [u64;2],
    inventory: u64,
    remaining: i64,
    expected: i64,
    transaction: u32,
    submitted: Instant,
    last_poll: Instant,
    last_observed: Option<i64>,
    attempted: bool,
}

// A Windows x64 leaf function can legitimately have no unwind record.
// Reject addresses inside another function, unreadable directories and
// non-executable pages. Only the pinned upstream getter RVAs may use the
// leaf exception, and only when their page belongs to the validated image.
fn function_entry(base: u64, rva: u64, text: CodeRange) -> Result<bool, &'static str> {
    if !text.contains(rva, 1) || !executable_address(base + rva) {
        return Err("Cash worker address not executable.");
    }
    let (directory, count) = exception_directory(base).ok_or("Cash PE exception directory unavailable.")?;
    let mut lo = 0usize;
    let mut hi = count;
    let mut reader = FastSafeReader::new();
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let [start,end,_] = reader.read::<[u32;3]>((directory+12*mid as u64) as usize)
            .ok_or("Cash PE unwind record unreadable.")?;
        let start = u64::from(start);
        let end = u64::from(end);
        if start == rva {
            return if end > start && text.contains(start, end - start) { Ok(true) }
                else { Err("Cash worker unwind entry malformed.") };
        }
        if start < rva {
            if rva < end { return Err("Cash worker points inside another function."); }
            lo = mid + 1;
        } else { hi = mid; }
    }
    Ok(false)
}

fn image_owned_code(base: u64, rva: u64) -> bool {
    let mut mbi = MEMORY_BASIC_INFORMATION::default();
    let n = unsafe { VirtualQuery((base + rva) as *const _, &mut mbi, std::mem::size_of::<MEMORY_BASIC_INFORMATION>()) };
    n != 0 && mbi.AllocationBase as u64 == base && mbi.State == MEM_COMMIT
        && mbi.Protect & (PAGE_GUARD | PAGE_NOACCESS) == 0
        && mbi.Protect & (PAGE_EXECUTE | PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY) != 0
}

fn cash_preflight(s: &Session) -> Result<(), &'static str> {
    cash_status("Validating cash reward workers");
    for (rva, allow_leaf, name) in [
        (CASH_INVENTORY_GET, true, "Cash inventory getter failed validation."),
        (CASH_BALANCE_GET, true, "Cash balance getter failed validation."),
        (CASH_REWARD_SUBMIT, false, "Cash reward submit worker failed validation."),
    ] {
        match function_entry(s.base, rva, s.text) {
            Ok(true) => {}
            Ok(false) if allow_leaf && image_owned_code(s.base, rva) => {
                tracing::info!(rva, "Known-build cash getter has no unwind record; executable image page verified");
            }
            result => {
                tracing::warn!(rva, ?result, name, "Cash reward worker validation failed");
                return Err(name);
            }
        }
    }
    let vtable = s.base+CASH_REQUEST_VTABLE;
    let first = safe_read::<u64>(vtable as usize).ok_or("Cash request vtable unreadable.")?;
    if !first.checked_sub(s.base).is_some_and(|rva| s.text.contains(rva,1))
        || !executable_address(first)
    { return Err("Cash request vtable target failed validation."); }
    if safe_read::<u32>((s.base+CASH_INVALID_TRANSACTION) as usize).is_none() {
        return Err("Cash transaction sentinel unavailable.");
    }
    Ok(())
}

fn cash_inventory(s: &Session) -> Result<u64,&'static str> {
    let get: extern "system" fn()->u64 = unsafe { std::mem::transmute((s.base+CASH_INVENTORY_GET) as usize) };
    let inv=get();
    if inv<0x10000 || safe_read::<u64>(inv as usize).is_none() {
        return Err("Player inventory unavailable.");
    }
    Ok(inv)
}

fn cash_balance(s: &Session, inventory: u64) -> Result<i64,&'static str> {
    let get: extern "system" fn(u64,u32,u32)->i64 = unsafe { std::mem::transmute((s.base+CASH_BALANCE_GET) as usize) };
    let amount = get(inventory,0x7C40_7083,0x96F2_DE61);
    if !(0..=CASH_MAX).contains(&amount) { return Err("Cash balance outside supported range."); }
    Ok(amount)
}

fn cash_batch(balance: i64, remaining: i64) -> Option<(i64,i64)> {
    if !(0..=CASH_MAX).contains(&balance) || remaining<=0 { return None; }
    if balance.checked_add(remaining)? > CASH_MAX { return None; }
    let amount=remaining.min(CASH_BATCH);
    Some((amount,balance+amount))
}

fn submit_cash_batch(s: &Session, state: &mut CashTransaction, epoch: u64) -> Result<(),&'static str> {
    if EPOCH.load(Ordering::Acquire)!=epoch { return Err("Cash request cancelled before next reward."); }
    if s.ped()?!=state.ped || cash_inventory(s)?!=state.inventory {
        return Err("Player or inventory changed; no further cash batches submitted.");
    }
    let before=cash_balance(s,state.inventory)?;
    let (amount,expected)=cash_batch(before,state.remaining).ok_or("Cash grant would exceed the supported balance limit.")?;
    let invalid=safe_read::<u32>((s.base+CASH_INVALID_TRANSACTION) as usize).ok_or("Cash transaction sentinel unavailable.")?;
    let reward=CashReward { hash:0x64C3_5A35,amount:amount as f32,flags:0 };
    let request=RewardRequest {
        vtable:s.base+CASH_REQUEST_VTABLE,context:0,kind:0xBC94_03C8,flags:0,
        reason:0xE945_8527,reserved:0,capacity:1,count:1,rewards:&reward,
        extra_capacity:0,extra_count:0,extra:std::ptr::null(),
    };
    let submit: extern "system" fn(u64,*mut u32,*const RewardRequest,u8) =
        unsafe { std::mem::transmute((s.base+CASH_REWARD_SUBMIT) as usize) };
    let mut transaction=invalid;
    state.attempted = true;
    cash_readback(expected, before, None);
    cash_status("Submitting game-owned reward");
    tracing::info!(amount, before, expected, "Submitting cash reward batch");
    submit(state.inventory,&mut transaction,&request,2);
    if transaction==invalid { return Err("Cash reward worker returned invalid transaction ID."); }
    state.transaction=transaction;
    state.remaining-=amount;
    state.expected=expected;
    state.submitted=Instant::now();
    state.last_poll=state.submitted;
    state.last_observed=Some(before);
    cash_readback(expected, before, Some(transaction));
    cash_status("Reward submitted; awaiting balance");
    tracing::info!(transaction,amount,expected,remaining=state.remaining,"Cash reward submitted; awaiting balance");
    Ok(())
}

fn tick_cash(s: &Session, job: &mut Request, amount: i64) -> Result<Step,&'static str> {
    if job.cash.is_none() {
        cash_preflight(s)?;
        let ped=s.ped()?;
        let inventory=cash_inventory(s)?;
        let now=Instant::now();
        // Keep the state even on a failed submission: an uncertain engine-owned
        // reward must not be retried or followed immediately by a direct write.
        job.cash=Some(CashTransaction { ped,inventory,remaining:amount,expected:0,transaction:0,
            submitted:now,last_poll:now,last_observed:None,attempted:false });
        let state=job.cash.as_mut().ok_or("Cash transaction state unavailable.")?;
        submit_cash_batch(s,state,job.epoch)?;
        job.queued=state.submitted;
        return Ok(Step::Pending);
    }
    let state=job.cash.as_mut().ok_or("Cash transaction state unavailable.")?;
    if state.last_poll.elapsed() < Duration::from_millis(100) { return Ok(Step::Pending); }
    state.last_poll=Instant::now();
    if s.ped()?!=state.ped || cash_inventory(s)?!=state.inventory {
        return Err("Cash transaction interrupted by player/inventory change; previous reward may still complete.");
    }
    let actual=cash_balance(s,state.inventory)?;
    if state.last_observed != Some(actual) {
        tracing::info!(transaction=state.transaction, actual, expected=state.expected, "Cash reward balance readback");
        state.last_observed=Some(actual);
    }
    cash_readback(state.expected, actual, Some(state.transaction));
    if actual==state.expected {
        if state.remaining==0 { return Ok(Step::Complete("All cash reward batches confirmed by balance readback.")); }
        submit_cash_batch(s,state,job.epoch)?;
        job.queued=state.submitted;
    } else if state.submitted.elapsed()>=Duration::from_secs(10) {
        tracing::warn!(transaction=state.transaction, actual, expected=state.expected, "Cash reward unconfirmed");
        return Err("Cash reward balance not confirmed; stopped without retrying.");
    }
    Ok(Step::Pending)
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
    fn reward_request_and_batch_layout() {
        assert_eq!(std::mem::size_of::<CashReward>(),12);
        assert_eq!(std::mem::size_of::<RewardRequest>(),0x40);
        assert_eq!(std::mem::offset_of!(RewardRequest,rewards),0x28);
        assert_eq!(cash_batch(200,120_000),Some((100_000,100_200)));
        assert_eq!(cash_batch(0,100),Some((100,100)));
        assert_eq!(cash_batch(100,1_000),Some((1_000,1_100)));
        assert_eq!(cash_batch(100,50),Some((50,150)));
        assert_eq!(cash_batch(CASH_MAX-1,2),None);
        assert_eq!(cash_batch(0,0),None);
    }
    #[test]
    fn focus_scale_and_full_readback_are_bounded() {
        assert_eq!(FOCUS_SLOTS, [0, 1]);
        assert!(normalized_focus(0.0));
        assert!(normalized_focus(0.5));
        assert!(focus_full(1.0));
        assert!(!focus_full(0.5));
        assert!(!normalized_focus(-0.1));
        assert!(!normalized_focus(100.0));
        assert!(!normalized_focus(f32::NAN));
        assert!(!focus_full(f32::INFINITY));
    }

    #[test]
    fn stamina_multiplier_inputs_and_readbacks_are_bounded() {
        assert!(requested_stamina_pair([0.0, 5.0]));
        assert!(requested_stamina_pair([0.25, 2.0]));
        assert!(!requested_stamina_pair([-0.01, 1.0]));
        assert!(!requested_stamina_pair([1.0, 5.25]));
        assert!(!requested_stamina_pair([f32::NAN, 1.0]));
        assert!(!readable_stamina_pair([1.0, f32::INFINITY]));
        assert!(readable_stamina_pair([0.5, 6.0]));
        assert!(same_stamina_pair([0.0, 2.0], [0.0, 2.0001]));
        assert!(!same_stamina_pair([0.0, 2.0], [1.0, 2.0]));
    }

    #[test]
    fn all_buffs_contains_three_distinct_handlers() {
        assert_eq!(BOOSTS.len(), 3);
        assert!(BOOSTS.iter().enumerate().all(|(i, n)| !BOOSTS[..i].contains(n)));
    }

    #[test]
    fn protagonist_keys_match_upstream() {
        assert_eq!(character_name(CHARACTERS[0]),"Lucia");
        assert_eq!(character_name(CHARACTERS[1]),"Jason");
        assert_eq!(character_name(0),"Unknown character");
        assert_eq!(character_from_player_hash(0xD058_819F), Some(CHARACTERS[0]));
        assert_eq!(character_from_player_hash(0x072B_3FF4), Some(CHARACTERS[1]));
        assert_eq!(character_from_player_hash(0), None);
    }
}
