//! Experimental, limited GTA VI script-native bridge for offline fitness actions.
//! The documented handler RVAs are candidates, NOT direct C++ function entry points.
//! Sources: https://github.com/ragetools/vi-natives (xboxsx-930)
//! ABI and TLS/hash-stub research: https://github.com/RAGEngineer/GTAVI-Native-Database
//! No native call is made unless the known PE, .text range, handler hash, TLS probe,
//! and an already-active script context all validate. Never impersonate a scrThread.
use crate::trainer::{self, RvaTable, safe_read};
use std::sync::Mutex;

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
// Cache only the read-only TLS signature search result; revalidate before every invocation.
static TLS_PROBE_CACHE: Mutex<Option<(u64, Option<u64>)>> = Mutex::new(None);

pub fn snapshot() -> Option<FitnessSnapshot> {
    SNAPSHOT.try_lock().ok().and_then(|s| *s)
}
pub fn clear() {
    *SNAPSHOT.lock().unwrap_or_else(|e| e.into_inner()) = None;
    *TLS_PROBE_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;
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

const TLS_PREFIX: [u8; 15] = [0x65,0x48,0x8B,0x04,0x25,0x58,0,0,0,0x48,0x8B,0,0x48,0x8B,0x90];
const TLS_SUFFIX: [u8; 10] = [0x31,0xC0,0x48,0x85,0xD2,0x75,0x03,0x89,0x01,0xC3];
fn tls_pattern(b: &[u8]) -> Option<u32> {
    if b.len() < 29 || b[..15] != TLS_PREFIX || b[19..29] != TLS_SUFFIX { return None; }
    let off = u32::from_le_bytes(b[15..19].try_into().ok()?);
    (off != 0 && off <= 0x10_0000).then_some(off)
}

fn discover_tls_probe(base: u64, text: CodeRange) -> Option<u64> {
    let mut found = None;
    let mut page = text.start;
    while page.checked_add(29).is_some_and(|v| v <= text.end) {
        // Read a page with overlap so a pattern crossing a boundary is not missed.
        // A completely unreadable page cannot contain a readable candidate.
        // Skip it rather than spending thousands of VirtualQuery calls on it.
        if text.contains(page, 4096) && safe_read::<[u8; 4096]>((base + page) as usize).is_none() {
            page += 4096;
            continue;
        }
        // On the last/partially readable page, scan individual candidate addresses.
        if text.contains(page, 4124) {
            if let Some(bytes) = safe_read::<[u8; 4124]>((base + page) as usize) {
                for (i, b) in bytes[..4096].iter().enumerate() {
                    if *b == TLS_PREFIX[0] && tls_pattern(&bytes[i..i+29]).is_some() {
                        if found.is_some() { return None; }
                        found = Some(page + i as u64);
                    }
                }
                page += 4096;
                continue;
            }
        }
        let end = (page + 4096).min(text.end - 28);
        for at in page..end {
            if safe_read::<u8>((base + at) as usize) == Some(TLS_PREFIX[0])
                && safe_read::<[u8; 29]>((base + at) as usize).and_then(|b| tls_pattern(&b)).is_some()
            {
                if found.is_some() { return None; }
                found = Some(at);
            }
        }
        page += 4096;
    }
    found
}

fn tls_offset(base: u64, text: CodeRange, r: &RvaTable) -> Option<u32> {
    let probe = if r.native_tls_probe_rva != 0 {
        r.native_tls_probe_rva
    } else {
        let mut cache = TLS_PROBE_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((cached_base, found)) = *cache {
            if cached_base == base { found? } else {
                let found = discover_tls_probe(base, text);
                *cache = Some((base, found));
                found?
            }
        } else {
            let found = discover_tls_probe(base, text);
            *cache = Some((base, found));
            found?
        }
    };
    if !text.contains(probe, 29) { return None; }
    tls_pattern(&safe_read::<[u8; 29]>((base + probe) as usize)?)
}

#[cfg(target_arch = "x86_64")]
fn active_script_thread(offset: u32) -> bool {
    let tls: usize;
    // Windows x64 TEB: read the current thread TLS array, never modify it.
    unsafe { core::arch::asm!("mov {}, gs:[0x58]", out(reg) tls, options(nostack, readonly, preserves_flags)); }
    let Some(slot0) = safe_read::<u64>(tls).filter(|&p| p > 0x10000) else { return false; };
    let Some(holder) = slot0.checked_add(u64::from(offset)).and_then(|p| safe_read::<u64>(p as usize)).filter(|&p| p > 0x10000) else { return false; };
    let Some(thread) = safe_read::<u64>((holder + 8) as usize).filter(|&p| p > 0x10000) else { return false; };
    safe_read::<u8>((thread + 0x344) as usize).is_some_and(|state| state != 7)
        && safe_read::<u64>((thread + 0x378) as usize).is_some_and(|p| p > 0x10000)
}
#[cfg(not(target_arch = "x86_64"))]
fn active_script_thread(_: u32) -> bool { false }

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
    arg_count: i32,
    reserved: u32,
}
#[repr(align(16))]
struct Aligned<const N: usize>([u64; N]);

struct Session { base: u64, text: CodeRange, tls: u32 }
impl Session {
    fn open(base: u64, r: &RvaTable) -> Result<Self, &'static str> {
        if !enabled(r) { return Err("Experimental fitness natives disabled in rvas.json."); }
        if !trainer::known_waypoint_build(base) { return Err("Experimental native backend: unsupported executable build."); }
        let text = text_range(base).ok_or("Title executable section unavailable.")?;
        // Reject an incompatible handler table before scanning the entire executable.
        if stub_hash(base, text, CURRENT_CHAR.0) != Some(CURRENT_CHAR.1) {
            return Err("Current-character native hash mismatch; this handler table is not compatible.");
        }
        let tls = tls_offset(base, text, r).ok_or("Unique script TLS signature not found; configure native_tls_probe_rva.")?;
        if !active_script_thread(tls) { return Err("No active scrThread in this hook; no native called."); }
        Ok(Self { base, text, tls })
    }

    fn handler(&self, native: (u64, u64)) -> Result<u64, &'static str> {
        if stub_hash(self.base, self.text, native.0) != Some(native.1) {
            return Err("Native handler hash does not match this executable.");
        }
        Ok(self.base + native.0)
    }

    fn call(&self, native: (u64, u64), args: &[u64]) -> Result<[u64; 4], &'static str> {
        if args.len() > 32 || !active_script_thread(self.tls) {
            return Err("No active script context for native call.");
        }
        let address = self.handler(native)?;
        let mut a = Aligned([0u64; 32]);
        a.0[..args.len()].copy_from_slice(args);
        let mut result = Aligned([u64::MAX; 4]);
        let mut ctx = Context {
            args: a.0.as_mut_ptr(), result: result.0.as_mut_ptr(),
            arg_count: args.len() as i32, reserved: 0,
        };
        let handler: extern "system" fn(*mut Context) =
            unsafe { std::mem::transmute(address as usize) };
        handler(&mut ctx);
        Ok(result.0)
    }
    fn scalar(&self, native: (u64,u64), args: &[u64]) -> Result<u32, &'static str> {
        let v = self.call(native, args)?[0] as u32;
        if v == u32::MAX { Err("Native returned no usable scalar.") } else { Ok(v) }
    }
    fn character(&self) -> Result<u32, &'static str> {
        let id = self.scalar(CURRENT_CHAR, &[])?;
        if character_name(id) == "Unknown character" { return Err("No supported active Story Mode character."); }
        Ok(id)
    }
    fn ped(&self) -> Result<[u64; 2], &'static str> {
        let _ = self.character()?;
        let ret = self.call(PED_ID, &[])?;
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
                    session.call(STAT_SET, &[u64::from(s.character), u64::from(slot), target as u64])?;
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
            session.call(native, &[lo, hi, u64::from(on), 1])?;
            Ok(if on { "Buff enable native issued; verify in-game buff icon." } else { "Buff disable native issued; verify in-game buff icon." })
        }
        FitnessAction::RefillFocus => {
            let [lo, hi] = session.ped()?;
            let old = f32::from_bits(session.scalar(FOCUS_GET, &[lo, hi, 0])?);
            if !(0.0..=1.01).contains(&old) { return Err("Focus meter scale not verified."); }
            if old < 0.99 {
                session.call(FOCUS_SET, &[lo, hi, 0, u64::from(1.0f32.to_bits())])?;
            }
            let new = f32::from_bits(session.scalar(FOCUS_GET, &[lo, hi, 0])?);
            if !(0.99..=1.01).contains(&new) { return Err("Focus meter readback did not reach full."); }
            Ok("Focus meter verified full (slot 0).")
        }
        FitnessAction::SetArmor => {
            if !(1..=1000).contains(&r.fitness_armor_amount) { return Err("Set a verified armor amount in rvas.json first."); }
            let [lo, hi] = session.ped()?;
            session.call(ARMOR_SET, &[lo, hi, r.fitness_armor_amount])?;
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
        assert_eq!(std::mem::align_of::<Aligned<32>>(), 16);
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
    fn character_hash_and_tls_probe_layout() {
        assert_eq!(joaat("player_jason"), 0x072B3FF4);
        assert_eq!(joaat("player_lucia"), 0xD058819F);
        let mut pattern = [0u8; 29];
        pattern[..15].copy_from_slice(&TLS_PREFIX);
        pattern[15..19].copy_from_slice(&0x1234u32.to_le_bytes());
        pattern[19..].copy_from_slice(&TLS_SUFFIX);
        assert_eq!(tls_pattern(&pattern), Some(0x1234));
        pattern[0] = 0;
        assert_eq!(tls_pattern(&pattern), None);
    }
}
