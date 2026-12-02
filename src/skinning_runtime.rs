//! Experimental render-only physique sculptor. Source layout and upload ABIs
//! adapted from joeplenty/menyoo-dx12 d8a6f478 (MIT).
//! Uses MinHook entry detours (three low-level upload routines), not live
//! unaligned CALL-displacement patches. All detours are process-lifetime.
use crate::{native_fitness, physique_plan::Entry, trainer::{self, RvaTable, safe_read, safe_write}};
use minhook::MinHook;
use std::cell::Cell;
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleExW;

#[derive(Clone, Copy, Debug)]
pub(crate) struct Target {
    pub epoch: u64,
    pub local_ped_address: u64,
    pub ped: u64,
    pub entity_id_offset: u64,
    pub entity_id: u32,
    pub vtable: u64,
    pub model: u64,
    pub owner: u64,
    pub wrap: u64,
    pub skel: u64,
    pub part0: u64,
    pub p0: usize,
    pub total: usize,
    pub bind_base: u64,
    pub parent_base: u64,
    pub sub: Option<(u64, u64)>,
}

fn read_at<T: Copy>(p: u64, offset: u64) -> Option<T> {
    safe_read::<T>(p.checked_add(offset)? as usize)
}

impl Target {
    fn same_entity(&self) -> bool {
        read_at::<u64>(self.local_ped_address, 0) == Some(self.ped)
            && read_at::<u64>(self.ped, 0) == Some(self.vtable)
            && read_at::<u32>(self.ped, self.entity_id_offset) == Some(self.entity_id)
            && read_at::<u64>(self.ped, 0x20)
                .filter(|&p| p > 0x10000)
                .and_then(|p| read_at::<u64>(p, 0x60)) == Some(self.model)
    }

    fn same_layout(&self) -> bool {
        self.same_entity()
            && read_at::<u64>(self.owner, 0x80) == Some(self.wrap)
            && read_at::<u64>(self.wrap, 0x40) == Some(self.skel)
            && read_at::<u64>(self.skel, 0x18) == Some(self.part0)
            && read_at::<i32>(self.skel, 0x1d0) == Some(self.p0 as i32)
            && read_at::<i32>(self.skel, 0x1d4) == Some(self.total as i32)
            && read_at::<u64>(self.part0, 0x30) == Some(self.bind_base)
            && read_at::<u64>(self.part0, 0x40) == Some(self.parent_base)
            && self.sub.is_none_or(|(b,p)| read_at::<u64>(self.skel, 0x1a0) == Some(b)
                && read_at::<u64>(self.skel, 0x198) == Some(p))
    }

    fn current(&self) -> bool {
        crate::hook::is_installed() && self.epoch == native_fitness::configuration_epoch()
            && self.same_layout()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Buffer {
    base: usize,
    slots: usize,
    objects: usize,
    map: usize,
}

impl Buffer {
    fn read(target: &Target) -> Option<Self> {
        let base = read_at::<u64>(target.skel, 0)? as usize;
        let slots = read_at::<i32>(target.skel, 0x1d8)?;
        if base <= 0x10000 || !(1..=4096).contains(&slots) { return None; }
        let slots = slots as usize;
        Some(Self { base, slots,
            objects: base.checked_add((slots+1).checked_mul(0x30)?)?,
            map: base.checked_add(slots.checked_mul(0x60)?.checked_add(0x30)?)?,
        })
    }

    fn slot(&self, bone: usize) -> Option<i16> {
        safe_read::<i16>(self.map.checked_add(bone.checked_mul(2)?)?)
    }

    fn object(&self, slot: usize) -> Option<usize> {
        if slot >= self.slots { return None; }
        self.objects.checked_add(slot.checked_mul(0x30)?)
    }
}

#[derive(Clone, Copy, Debug)]
struct Pose {
    q: [f32; 4],
    pos: [f32; 3],
    scale: [f32; 3],
}

impl Pose {
    fn from_object(raw: [f32; 12]) -> Option<Self> {
        let q = [raw[0],raw[1],raw[2],raw[3]];
        let norm2 = q.iter().map(|v| v*v).sum::<f32>();
        let pos = [raw[4],raw[5],raw[6]];
        let scale = [raw[8],raw[9],raw[10]];
        if !(0.5..=1.5).contains(&norm2)
            || !pos.iter().all(|v| v.is_finite() && v.abs() < 10000.0)
            || !scale.iter().all(|v| v.is_finite() && v.abs() < 100.0)
        { return None; }
        let inv = norm2.sqrt().recip();
        Some(Self { q: q.map(|v| v*inv), pos, scale })
    }
}

#[derive(Clone, Copy)]
struct Sample {
    original: Pose,
    position: [f32; 3],
    factor: [f32; 3],
}

fn rotate(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    let t = [
        2.0*(q[1]*v[2]-q[2]*v[1]),
        2.0*(q[2]*v[0]-q[0]*v[2]),
        2.0*(q[0]*v[1]-q[1]*v[0]),
    ];
    [
        v[0]+q[3]*t[0]+q[1]*t[2]-q[2]*t[1],
        v[1]+q[3]*t[1]+q[2]*t[0]-q[0]*t[2],
        v[2]+q[3]*t[2]+q[0]*t[1]-q[1]*t[0],
    ]
}

fn shifted_position(pos: [f32; 3], parent: Sample) -> [f32; 3] {
    let v = std::array::from_fn(|i| pos[i]-parent.original.pos[i]);
    let q = parent.original.q;
    let local = rotate([-q[0],-q[1],-q[2],q[3]],v);
    let scaled = rotate(q,std::array::from_fn(|i| local[i]*parent.factor[i]));
    std::array::from_fn(|i| parent.position[i]+scaled[i])
}

#[derive(Clone, Copy)]
struct Edit {
    address: usize,
    before: [f32; 3],
    after: [f32; 3],
}

struct Active {
    target: Target,
    generation: u64,
    fat: f32,
    muscle: f32,
    entries: Vec<Entry>,
    samples: Vec<Option<Sample>>,
    edits: Vec<Edit>,
}

static INSTALL: Mutex<Option<Result<[usize;3], &'static str>>> = Mutex::new(None);
static ORIGINAL: [AtomicUsize;3] = [const { AtomicUsize::new(0) };3];
static PLAN: Mutex<Option<Active>> = Mutex::new(None);
static GENERATION: AtomicU64 = AtomicU64::new(1);
static ACTIVE_SKEL: AtomicU64 = AtomicU64::new(0);
static IN_FLIGHT: AtomicU64 = AtomicU64::new(0);
static FAULT: AtomicBool = AtomicBool::new(false);
static UPLOADS: AtomicU64 = AtomicU64::new(0);
static SKIPPED: AtomicU64 = AtomicU64::new(0);
thread_local! { static INSIDE: Cell<bool> = const { Cell::new(false) }; }

pub(crate) fn generation() -> u64 { GENERATION.load(Ordering::Acquire) }
pub(crate) fn clear() {
    GENERATION.fetch_add(1, Ordering::AcqRel);
    ACTIVE_SKEL.store(0, Ordering::Release);
}
pub(crate) fn busy_or_active() -> bool {
    ACTIVE_SKEL.load(Ordering::Acquire) != 0 || IN_FLIGHT.load(Ordering::Acquire) != 0
}

fn fault() {
    FAULT.store(true, Ordering::Release);
    clear();
}

pub(crate) fn configured(r: &RvaTable) -> bool {
    r.experimental_skinning_render == 1 && !FAULT.load(Ordering::Acquire)
        && [r.skin_mtx_callsite,r.skin_mtx_orig_target,r.skin_mtx_lod_callsite_1,
            r.skin_mtx_lod_callsite_2,r.skin_mtx_lod_orig_target,r.skin_mtx_mp_callsite_1,
            r.skin_mtx_mp_callsite_2,r.skin_mtx_mp_callsite_3,r.skin_mtx_mp_callsite_4,
            r.skin_mtx_mp_callsite_5,r.skin_mtx_mp_orig_target].into_iter().all(|v| v != 0)
}

fn validated_targets(base: u64, r: &RvaTable) -> Result<[usize;3], &'static str> {
    let checked = |rva| native_fitness::checked_internal_rva(base, rva)
        .ok_or("Missing or nonexecutable skinning RVA.");
    let targets = [checked(r.skin_mtx_orig_target)?, checked(r.skin_mtx_lod_orig_target)?,
        checked(r.skin_mtx_mp_orig_target)?];
    if targets[0] == targets[1] || targets[0] == targets[2] || targets[1] == targets[2] {
        return Err("Skinning upload targets alias.");
    }
    let sites = [(r.skin_mtx_callsite,0usize),(r.skin_mtx_lod_callsite_1,1),
        (r.skin_mtx_lod_callsite_2,1),(r.skin_mtx_mp_callsite_1,2),(r.skin_mtx_mp_callsite_2,2),
        (r.skin_mtx_mp_callsite_3,2),(r.skin_mtx_mp_callsite_4,2),(r.skin_mtx_mp_callsite_5,2)];
    for (i,(rva, group)) in sites.iter().copied().enumerate() {
        if sites[..i].iter().any(|&(other,_)| other == rva) {
            return Err("Skinning callsites alias.");
        }
        let site = checked(rva)?;
        checked(rva.checked_add(4).ok_or("Skinning callsite overflow.")?)?;
        let bytes = safe_read::<[u8;5]>(site).ok_or("Skinning CALL unreadable.")?;
        let rel = i32::from_le_bytes([bytes[1],bytes[2],bytes[3],bytes[4]]);
        if bytes[0] != 0xE8 || site.checked_add(5).and_then(|n| n.checked_add_signed(rel as isize)) != Some(targets[group]) {
            return Err("Skinning CALL target mismatch; no detours installed.");
        }
    }
    Ok(targets)
}

// A stable process-lifetime original trampoline is essential: a render
// worker may still be returning through a detour after the main hook stops.
pub(crate) fn install(base: u64, r: &RvaTable) -> Result<(), &'static str> {
    if !configured(r) { return Err("Experimental render mappings unavailable."); }
    let targets = validated_targets(base,r)?;
    let mut state = INSTALL.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(result) = *state {
        return match result {
            Ok(old) if old == targets => Ok(()),
            Ok(_) => Err("Skinning targets changed; restart the game."),
            Err(reason) => Err(reason),
        };
    }
    let callbacks = [base_upload as *const () as *mut c_void, lod_upload as *const () as *mut c_void,
        metaped_upload as *const () as *mut c_void];
    let mut module = std::ptr::null_mut();
    if unsafe { GetModuleHandleExW(0x4|0x1, callbacks[0] as *const u16, &mut module) } == 0 {
        return Err("Could not pin Menyoo render callbacks.");
    }
    // Create all disabled hooks before publishing the originals or enabling
    // any callback. MinHook handles thread suspension/instruction relocation.
    for i in 0..targets.len() {
        let target = targets[i] as *mut c_void;
        match unsafe { MinHook::create_hook(target,callbacks[i]) } {
            Ok(orig) if !orig.is_null() => ORIGINAL[i].store(orig as usize,Ordering::Release),
            result => {
                if matches!(result, Ok(_)) { let _ = unsafe { MinHook::remove_hook(target) }; }
                for &old in &targets[..i] { let _ = unsafe { MinHook::remove_hook(old as *mut c_void) }; }
                let reason = "Skinning detour creation failed; restart before retrying.";
                *state = Some(Err(reason));
                return Err(reason);
            }
        }
    }
    for &target in &targets {
        if unsafe { MinHook::enable_hook(target as *mut c_void) }.is_err() {
            // Some detours may be enabled. Never free their trampolines or
            // claim rollback; remain pass-through until process restart.
            let reason = "Partial render hook install; pass-through until game restart.";
            *state = Some(Err(reason));
            fault();
            return Err(reason);
        }
    }
    *state = Some(Ok(targets));
    Ok(())
}

pub(crate) fn settings(ped: u64, epoch: u64) -> Result<(f32,f32), &'static str> {
    if ACTIVE_SKEL.load(Ordering::Acquire) == 0 { return Ok((0.0,0.0)); }
    let p = PLAN.try_lock().map_err(|_| "Render upload busy; retry.")?;
    Ok(p.as_ref().filter(|a| a.target.ped == ped && a.target.epoch == epoch
        && a.generation == generation() && a.target.skel == ACTIVE_SKEL.load(Ordering::Acquire))
        .map_or((0.0,0.0),|a| (a.fat,a.muscle)))
}

pub(crate) fn publish(target: Target, entries: Vec<Entry>, fat: f32, muscle: f32, request: u64)
    -> Result<(), &'static str>
{
    if FAULT.load(Ordering::Acquire) || request != generation() || !target.current() {
        return Err("Render plan cancelled or target changed.");
    }
    if entries.is_empty() || entries.len() > crate::physique_plan::MAX_PLAN_BONES
        || !fat.is_finite() || !muscle.is_finite()
        || !entries.iter().enumerate().all(|(i,e)| e.bone < target.total
            && e.parent_entry.is_none_or(|p| p < i)
            && e.scale.iter().all(|v| v.is_finite() && (0.58..=2.15).contains(v)))
    { return Err("Invalid render plan."); }
    let mut p = PLAN.try_lock().map_err(|_| "Render upload busy; retry.")?;
    if request != generation() || !target.current() { return Err("Render target changed."); }
    let count = entries.len();
    *p = Some(Active { target, generation:request, fat, muscle, entries,
        samples:vec![None;count], edits:Vec::with_capacity(count*2) });
    UPLOADS.store(0,Ordering::Relaxed);
    SKIPPED.store(0,Ordering::Relaxed);
    ACTIVE_SKEL.store(target.skel,Ordering::Release);
    if request != generation() || !target.current() {
        ACTIVE_SKEL.store(0,Ordering::Release);
        return Err("Render plan cancelled.");
    }
    Ok(())
}

pub(crate) fn status() -> String {
    if FAULT.load(Ordering::Acquire) { return "Fault - restart game".into(); }
    let active = ACTIVE_SKEL.load(Ordering::Acquire) != 0;
    if active {
        return format!("{} applied / {} skipped",UPLOADS.load(Ordering::Relaxed),SKIPPED.load(Ordering::Relaxed));
    }
    if IN_FLIGHT.load(Ordering::Acquire) != 0 { return "Reset pending".into(); }
    match INSTALL.try_lock() {
        Ok(s) => match *s {
            Some(Ok(_)) => "Idle / pass-through".into(),
            Some(Err(_)) => "Install failed - restart".into(),
            None => "Not installed".into(),
        },
        Err(_) => "Installing".into(),
    }
}

fn add_edit(out: &mut Vec<Edit>, address: usize, before: [f32;3], after: [f32;3]) -> Option<()> {
    if !after.iter().all(|v| v.is_finite() && v.abs() < 10000.0) { return None; }
    if before.iter().zip(after).any(|(a,b)| (*a-b).abs() > 1e-5) {
        if !trainer::is_writable_range(address,12) { return None; }
        out.push(Edit { address,before,after });
    }
    Some(())
}

// No engine writes during planning. Missing LOD slots (-1) are normal;
// aliased slots, invalid transforms and malformed maps fail the entire upload.
fn prepare(a: &mut Active, buffer: Buffer) -> Option<()> {
    a.edits.clear();
    a.samples.fill(None);
    let mut seen = [0u64;64];
    for (i,e) in a.entries.iter().enumerate() {
        let slot = buffer.slot(e.bone)?;
        if slot == -1 { continue; }
        if slot < 0 || slot as usize >= buffer.slots { return None; }
        let slot = slot as usize;
        let bit = 1u64 << (slot & 63);
        if seen[slot/64] & bit != 0 { return None; }
        seen[slot/64] |= bit;
        let object = buffer.object(slot)?;
        let pose = Pose::from_object(safe_read::<[f32;12]>(object)?)?;
        let position = e.parent_entry.and_then(|p| a.samples[p])
            .map_or(pose.pos,|p| shifted_position(pose.pos,p));
        let scale = std::array::from_fn(|j| pose.scale[j]*e.scale[j]);
        if !scale.iter().all(|v| v.is_finite() && v.abs()<215.0) { return None; }
        a.samples[i] = Some(Sample { original:pose,position,factor:e.scale });
        add_edit(&mut a.edits,object.checked_add(0x10)?,pose.pos,position)?;
        add_edit(&mut a.edits,object.checked_add(0x20)?,pose.scale,scale)?;
    }
    Some(())
}

struct Flight;
impl Flight {
    fn new(skel:u64) -> Self {
        IN_FLIGHT.store(skel,Ordering::Release);
        INSIDE.with(|c| c.set(true));
        Self
    }
}
impl Drop for Flight {
    fn drop(&mut self) {
        INSIDE.with(|c| c.set(false));
        IN_FLIGHT.store(0,Ordering::Release);
    }
}

struct Restore<'a> {
    target: &'a Target,
    buffer: Buffer,
    edits: &'a [Edit],
    applied: usize,
}

impl Restore<'_> {
    fn apply(&mut self) -> bool {
        for e in self.edits {
            if safe_read::<[f32;3]>(e.address) != Some(e.before)
                || !safe_write(e.address,e.after) { return false; }
            self.applied += 1;
        }
        true
    }

    fn restore(&mut self) {
        if self.applied == 0 { return; }
        if !self.target.same_layout() || Buffer::read(self.target) != Some(self.buffer) {
            self.applied = 0;
            fault();
            return;
        }
        let mut ok = true;
        for e in self.edits[..self.applied].iter().rev() {
            // Do not overwrite an unexpected engine-side modification.
            if safe_read::<[f32;3]>(e.address) != Some(e.after)
                || !safe_write(e.address,e.before)
                || safe_read::<[f32;3]>(e.address) != Some(e.before) { ok = false; }
        }
        self.applied = 0;
        if !ok { fault(); }
    }
}

impl Drop for Restore<'_> { fn drop(&mut self) { self.restore(); } }

// Serialize only matching low-level uploads. Recursion on the same thread
// calls the original directly, avoiding a second temporary transformation.
// The per-ped orchestration routine is deliberately NOT detoured because
// its worker scheduling/join behavior has not been verified.
fn with_pose<F:FnOnce()>(skel:u64,f:F) {
    if skel == 0 || (skel != ACTIVE_SKEL.load(Ordering::Acquire) && skel != IN_FLIGHT.load(Ordering::Acquire))
        || INSIDE.with(|c| c.get())
    { f(); return; }
    let Ok(mut state) = PLAN.lock() else { f(); return; };
    let Some(a) = state.as_mut() else { drop(state); f(); return; };
    if a.target.skel != skel || ACTIVE_SKEL.load(Ordering::Acquire) != skel {
        drop(state); f(); return;
    }
    let flight = Flight::new(skel);
    if a.generation != generation() || !a.target.current() || FAULT.load(Ordering::Acquire)
        || ACTIVE_SKEL.load(Ordering::Acquire) != skel
    {
        clear();
        drop(flight); drop(state); f(); return;
    }
    let Some(buffer) = Buffer::read(&a.target) else {
        SKIPPED.fetch_add(1,Ordering::Relaxed);
        drop(flight); drop(state); f(); return;
    };
    if prepare(a,buffer).is_none() || a.edits.is_empty() || !a.target.current()
        || Buffer::read(&a.target) != Some(buffer) || a.generation != generation()
    {
        SKIPPED.fetch_add(1,Ordering::Relaxed);
        drop(flight); drop(state); f(); return;
    }
    let mut restore = Restore { target:&a.target, buffer, edits:&a.edits, applied:0 };
    if !restore.apply() {
        restore.restore();
        fault();
        drop(restore); drop(flight); drop(state); f(); return;
    }
    f();
    restore.restore();
    if !FAULT.load(Ordering::Acquire) { UPLOADS.fetch_add(1,Ordering::Relaxed); }
    // Restore drops before Flight and before the plan mutex is released.
}

extern "system" fn base_upload(job:*mut u8) {
    let address = ORIGINAL[0].load(Ordering::Acquire);
    if address == 0 { return; } // unreachable for an enabled detour
    let original:extern "system" fn(*mut u8) = unsafe { std::mem::transmute(address) };
    if ACTIVE_SKEL.load(Ordering::Relaxed)==0 && IN_FLIGHT.load(Ordering::Relaxed)==0 {
        original(job); return;
    }
    let skel = safe_read::<u64>(job as usize).unwrap_or(0);
    with_pose(skel,|| original(job));
}

extern "system" fn lod_upload(skel:u64,out:u64,count:u32,remap:u64) {
    let address = ORIGINAL[1].load(Ordering::Acquire);
    if address == 0 { return; }
    let original:extern "system" fn(u64,u64,u32,u64) = unsafe { std::mem::transmute(address) };
    with_pose(skel,|| original(skel,out,count,remap));
}

extern "system" fn metaped_upload(out:u64,skel:u64,remap:u64,count:u32,dq:u8) {
    let address = ORIGINAL[2].load(Ordering::Acquire);
    if address == 0 { return; }
    let original:extern "system" fn(u64,u64,u64,u32,u8) = unsafe { std::mem::transmute(address) };
    with_pose(skel,|| original(out,skel,remap,count,dq));
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn child_shift_uses_parent_local_axes_and_preserves_anchors() {
        let p = Sample { original:Pose { q:[0.0,0.0,0.0,1.0],pos:[1.0,2.0,3.0],scale:[1.0;3] },
            position:[2.0,2.0,3.0],factor:[2.0,1.0,1.0] };
        assert_eq!(shifted_position([2.0,3.0,4.0],p),[4.0,3.0,4.0]);
        let q = std::f32::consts::FRAC_1_SQRT_2;
        let p = Sample { original:Pose { q:[0.0,0.0,q,q],pos:[0.0;3],scale:[1.0;3] },
            position:[0.0;3],factor:[2.0,1.0,1.0] };
        let v = shifted_position([0.0,1.0,0.0],p);
        assert!(v[0].abs()<1e-5 && (v[1]-2.0).abs()<1e-5 && v[2].abs()<1e-5);
    }
    #[test]
    fn malformed_pose_rejected() {
        assert!(Pose::from_object([0.0;12]).is_none());
        let mut raw = [0.0;12]; raw[3]=1.0; raw[8]=1.0; raw[9]=1.0; raw[10]=1.0;
        assert!(Pose::from_object(raw).is_some());
        raw[4]=f32::NAN;
        assert!(Pose::from_object(raw).is_none());
    }
    #[test]
    fn render_is_opt_in() { assert!(!configured(&RvaTable::default())); }
}
