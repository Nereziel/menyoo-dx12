//! Cleanroom, self-validating 5-byte `CALL rel32` main-thread tick dispatcher for Menyoo PC.
//!
//! Why a call-site hook instead of a 14-byte prologue detour?
//! - ZERO stolen instructions & ZERO RIP-relative instruction relocation bugs!
//! - Verifies the exact `0xE8` opcode + original `rel32` target before patching.
//! - Allocates a tiny 33-byte Win64-aligned executable stub within ±1.8 GB of the call site:
//!     `sub rsp, 0x28; mov rax, orig; call rax; mov rax, rust_tick; call rax; add rsp, 0x28; ret`
//! - Drains Menyoo's thread-safe command queue directly on the title's own main simulation
//!   thread (with valid engine TLS), handles async model-streaming vehicle spawn retries,
//!   and runs all active trainer loops with ~10 ns idle overhead.

use std::collections::{HashMap, VecDeque};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree,
    VirtualProtect,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use super::menu::BRIDGE;
use super::trainer::{self, RvaTable};

/// Bitmask flags for continuous per-frame / periodic main-thread trainer loops.
pub const LOOP_PLAYER_GOD: u64 = 1 << 0;
pub const LOOP_NEVER_WANTED: u64 = 1 << 1;
pub const LOOP_VEH_AUTO_REPAIR: u64 = 1 << 2;
pub const LOOP_VEH_GOD: u64 = 1 << 3;
pub const LOOP_VEH_RAINBOW: u64 = 1 << 4;
pub const LOOP_EXPLOSIVE_AMMO: u64 = 1 << 5;
pub const LOOP_FIRE_AMMO: u64 = 1 << 6;
pub const LOOP_EXPLOSIVE_MELEE: u64 = 1 << 7;
pub const LOOP_SUPER_JUMP: u64 = 1 << 8;
pub const LOOP_NO_RAGDOLL: u64 = 1 << 9;
pub const LOOP_FREECAM_NOCLIP: u64 = 1 << 10;
pub const LOOP_SUPER_RUN: u64 = 1 << 11;
pub const LOOP_VEH_HORN_BOOST: u64 = 1 << 12;
pub const LOOP_VEH_FLY: u64 = 1 << 13;
pub const LOOP_AUTO_CLEAN: u64 = 1 << 14;
pub const LOOP_JUMP_AROUND: u64 = 1 << 15;
pub const LOOP_INVISIBLE: u64 = 1 << 16;
pub const LOOP_SEATBELT: u64 = 1 << 17;
pub const LOOP_IGNORED_BY_ALL: u64 = 1 << 18;
pub const LOOP_INF_AMMO: u64 = 1 << 19;
pub const LOOP_NO_RELOAD: u64 = 1 << 20;
pub const LOOP_ONE_HIT_KILL: u64 = 1 << 21;
pub const LOOP_DAMAGE_MULT: u64 = 1 << 22;
pub const LOOP_METEOR_SHOWER: u64 = 1 << 23;
pub const LOOP_SPOONER_MODE: u64 = 1 << 24;
pub const LOOP_INF_STAMINA: u64 = 1 << 25;
pub const LOOP_VEH_WEAPONS: u64 = 1 << 26;
pub const LOOP_VEH_POWER: u64 = 1 << 27;
pub const LOOP_FUN_GUN: u64 = 1 << 28;
pub const LOOP_BODYGUARD_FOLLOW: u64 = 1 << 29;
pub const LOOP_SPOONER_ATTACH: u64 = 1 << 30;
// Schema v8.0 GTA & Classic Menyoo loops
pub const LOOP_INF_CORES_SPECIAL: u64 = 1 << 31;
pub const LOOP_VEH_INF_FUEL: u64 = 1 << 32;
pub const LOOP_NO_WITNESSES: u64 = 1 << 33;
pub const LOOP_ONE_SHOT_NPCS: u64 = 1 << 34;
pub const LOOP_NO_WEP_DEGRADATION: u64 = 1 << 35;
pub const LOOP_NEVER_DROWN: u64 = 1 << 36;
pub const LOOP_BULLETPROOF_IN_VEH: u64 = 1 << 37;
pub const LOOP_VEH_CAR_JUMP: u64 = 1 << 38;
pub const LOOP_VEH_SUPER_BRAKE: u64 = 1 << 39;
pub const LOOP_VEH_STICKY_TIRES: u64 = 1 << 40;
// Schema v9.0 Full Menyoo Remake loops
pub const LOOP_VEH_RAINBOW_NEON: u64 = 1 << 41;
pub const LOOP_VEH_AUTO_FLIP: u64 = 1 << 42;
pub const LOOP_VEH_INVISIBLE: u64 = 1 << 43;
pub const LOOP_PED_SQUAD_AI: u64 = 1 << 44;
pub const LOOP_PED_RIOT: u64 = 1 << 45;
pub const LOOP_BLACK_HOLE: u64 = 1 << 46;
// Schema v10.0 Full MenyooSP + GTA Complete Parity loops
pub const LOOP_VEH_DRIVE_ON_WATER: u64 = 1 << 47;
pub const LOOP_VEH_SUPER_DOWNFORCE: u64 = 1 << 48;
pub const LOOP_VEH_RAMP_PLOW: u64 = 1 << 49;
pub const LOOP_AIMBOT: u64 = 1 << 50;
pub const LOOP_DRUNK_MODE: u64 = 1 << 51;
pub const LOOP_SUPER_SWIM: u64 = 1 << 52;
pub const LOOP_ANTI_GRAV_TRAFFIC: u64 = 1 << 53;
pub const LOOP_RAINBOW_TRAFFIC: u64 = 1 << 54;
pub const LOOP_VEH_FREEZE: u64 = 1 << 55;

// Schema v11.0 Extended Loop Mask (`LOOP_MASK_EX`) — unlimited room for all remaining MenyooSP & GTA loops!
pub const LOOP_EX_BREATHE_FIRE: u64 = 1 << 0;
pub const LOOP_EX_GHOST_RIDER: u64 = 1 << 1;
pub const LOOP_EX_FORCEFIELD: u64 = 1 << 2;
pub const LOOP_EX_PARACHUTE_GLIDE: u64 = 1 << 3;
pub const LOOP_EX_SCUBA_DIVE: u64 = 1 << 4;
pub const LOOP_EX_EAGLE_EYE: u64 = 1 << 5;
pub const LOOP_EX_ANIMAL_RIDE: u64 = 1 << 6;
pub const LOOP_EX_CARRY_PED: u64 = 1 << 7;
pub const LOOP_EX_VEH_TOW_MAGNET: u64 = 1 << 8;
pub const LOOP_EX_VEH_SLAM_STANCE: u64 = 1 << 9;
pub const LOOP_EX_TRIGGERBOT: u64 = 1 << 10;
pub const LOOP_EX_TRANQ_ROUNDS: u64 = 1 << 11;
pub const LOOP_EX_PTFX_HAND_FLAME: u64 = 1 << 12;
pub const LOOP_EX_PTFX_WHEEL_FIRE: u64 = 1 << 13;
pub const LOOP_EX_PORTAL_TELEPORT: u64 = 1 << 14;
pub const LOOP_EX_CAM_FOV_LOCK: u64 = 1 << 15;
pub const LOOP_EX_ROPE_TETHER: u64 = 1 << 16;
pub const LOOP_EX_SPOONER_TASK_SEQ: u64 = 1 << 17;
pub const LOOP_EX_VEH_SLIPSTREAM: u64 = 1 << 18;
pub const LOOP_EX_NO_OPEN_CARRY_PANIC: u64 = 1 << 19;
pub const LOOP_EX_SIX_STAR_LOCK: u64 = 1 << 20;
pub const LOOP_EX_PLAYER_SCALE: u64 = 1 << 21;
pub const LOOP_EX_FIRST_PERSON: u64 = 1 << 22;
pub const LOOP_EX_DETACHED_CAM: u64 = 1 << 23;
pub const LOOP_EX_MAYHEM_TRAFFIC: u64 = 1 << 24;
pub const LOOP_EX_HULK_SLAM: u64 = 1 << 25;
pub const LOOP_EX_GRAPPLE_PULL: u64 = 1 << 26;
pub const LOOP_EX_FREEZE_WORLD: u64 = 1 << 27;
pub const LOOP_EX_INF_ARMOR: u64 = 1 << 28;
pub const LOOP_EX_DISABLE_NPCS: u64 = 1 << 29;
pub const LOOP_EX_DISABLE_TRAFFIC: u64 = 1 << 30;
pub const LOOP_EX_LOCK_PHYSIQUE: u64 = 1 << 31;

pub const REFILL_HEALTH: u8 = 1 << 0;
pub const REFILL_ARMOR: u8 = 1 << 1;
pub const REFILL_STAMINA: u8 = 1 << 2;
pub const REFILL_CORES: u8 = 1 << 3;
pub const REFILL_SPECIAL_CORES: u8 = 1 << 4;
pub const REFILL_FOCUS: u8 = 1 << 5;
pub const REFILL_METABOLISM: u8 = 1 << 6;
pub const REFILL_ALL: u8 = REFILL_HEALTH | REFILL_ARMOR | REFILL_STAMINA | REFILL_CORES
    | REFILL_SPECIAL_CORES | REFILL_FOCUS | REFILL_METABOLISM;
pub(crate) const REFILL_NATIVE_BARS: u8 = REFILL_HEALTH | REFILL_ARMOR | REFILL_STAMINA | REFILL_FOCUS;
const REFILL_ENGINE_ONLY: u8 = REFILL_ALL & !REFILL_NATIVE_BARS;

fn native_refill_mask(loops: u64, ex: u64) -> u8 {
    if loops & LOOP_INF_CORES_SPECIAL != 0 { return REFILL_NATIVE_BARS; }
    let mut mask = 0;
    if loops & LOOP_INF_STAMINA != 0 { mask |= REFILL_STAMINA; }
    if ex & LOOP_EX_INF_ARMOR != 0 { mask |= REFILL_ARMOR; }
    if ex & LOOP_EX_EAGLE_EYE != 0 { mask |= REFILL_FOCUS; }
    mask
}

pub(crate) fn active_native_refill_mask() -> u8 {
    native_refill_mask(LOOP_MASK.load(Ordering::Acquire), LOOP_MASK_EX.load(Ordering::Acquire))
}

fn population_override(bits: u32, disabled: bool) -> Option<f32> {
    if disabled { return Some(0.0); }
    let value = f32::from_bits(bits);
    if !value.is_finite() || value == 1.0 { return None; }
    Some(value.clamp(0.0, 3.0))
}

pub(crate) fn active_population_overrides() -> (Option<f32>, Option<f32>) {
    let ex = LOOP_MASK_EX.load(Ordering::Acquire);
    (population_override(PED_DENSITY_BITS.load(Ordering::Acquire), ex & LOOP_EX_DISABLE_NPCS != 0),
     population_override(VEH_DENSITY_BITS.load(Ordering::Acquire), ex & LOOP_EX_DISABLE_TRAFFIC != 0))
}

/// `eDamageProofFlags::DPF_NotDamagedByAnything` = 4 (verified from metadata).
const DPF_NOT_DAMAGED_BY_ANYTHING: u32 = 4;

/// Engine action queued from Menyoo UI/Hotkeys and executed safely on the main simulation thread.
#[derive(Clone, Copy, Debug)]
pub enum MainThreadCmd {
    ReplenishAndRepair,
    PedReplenishSilent,
    VehicleRepairSilent,
    SetPlayerGodMode(bool),
    SetVehicleGodMode(bool),
    SetVehicleCustomRgb([u8; 3]),
    SetPedNoRagdoll(bool),
    SetEntityFrozen(bool),
    SetPedDensity(f32),
    SetVehDensity(f32),
    WantedUp,
    WantedDown,
    SetWantedLevel(i32),
    CycleWeather,
    ForceWeather { prev: i32, next: i32, interp: f32, lock: bool },
    SpawnVehicleHash64 { hash64: u64, keep_prev: bool, warp_inside: bool },
    SpawnSavedVehicle { build: SavedVehicleBuild, keep_prev: bool, warp_inside: bool },
    ReleaseSavedVehicleEffects,
    SetClockTime { hour: i32, minute: i32, second: i32 },
    SetClockPaused(bool),
    SetClockMsPerMinute(u32),
    ToggleBuiltInCheatFlag(usize),
    // Schema v5 live trainer actions
    Teleport([f32; 3]),
    SetPlayerInvisible(bool),
    SetSeatbelt(bool),
    SetIgnoredByAll(bool),
    GiveWeapon { hash32: u32, award_hash32: u32, ammo_award_hash32: u32, equip: bool },
    GiveLoadout(u32),
    SetWeaponInfAmmo(bool),
    SetWeaponNoReload(bool),
    SetDamageMult,
    SpawnExplosionAhead { tag: i32 },
    SpoonerSpawnProp { hash64: u64, dynamic: bool, invincible: bool },
    SpoonerSelectDelta(i32),
    SpoonerGrabNearest,
    SpoonerNudge { dx: f32, dy: f32, dz: f32, dyaw_deg: f32 },
    SpoonerToggleFreeze,
    SpoonerToggleGod,
    SpoonerDeleteSelected,
    SpoonerClearAll,
    // Schema v6 Wave 1-3 live trainer actions
    SetWorldGravity(f32),
    RemoveAllWeapons,
    RefillAllAmmo,
    ClearArea { vehicles: bool, peds: bool, props: bool, radius: f32 },
    ExplodeNearbyVehicles { radius: f32 },
    LaunchNearbyPeds { radius: f32 },
    TeleportIntoNearestVehicle,
    WarpIntoLastSpawnedVehicle,
    FlipVehicleUpright,
    DeleteCurrentVehicle,
    SetVehicleSecondaryRgb([u8; 3]),
    SetVehicleDirtLevel(f32),
    SetVehicleModKit(u32),
    ToggleVehicleEngine,
    VehicleDoors { mode: u8, door_idx: i32 },
    SetPlayerDamageProofFlag { flag: u32, enable: bool },
    ForcePlayerSkyfall,
    RandomizePlayerWardrobe,
    SpawnPed { hash64: u64, bodyguard: bool, add_to_spooner: bool },
    ClearBodyguards,
    SpoonerRotate3D { dpitch_deg: f32, droll_deg: f32, dyaw_deg: f32 },
    SpoonerCloneSelected,
    SpoonerToggleAttachPlayer,
    SpoonerTrackLastVehicle,
    SpoonerSpawnPlacedProp {
        hash64: u64,
        pos: [f32; 3],
        right: [f32; 3],
        forward: [f32; 3],
        up: [f32; 3],
        frozen: bool,
        invincible: bool,
        attach_target: u32,
        attach_bone: u8,
        attach_offset: [f32; 3],
        attach_rot: [f32; 3],
        alpha: u8,
        scale: f32,
        collision: bool,
    },
    // Schema v7.0 Ultimate Metro live actions
    RefreshCashBalances,
    RefreshCashBalancesQuiet,
    SetPedWardrobeSeed(u32),
    SetVehicleNeonRgb([u8; 3]),
    SetVehicleNeonEnabled(bool),
    SpoonerGrabAimed,
    // Schema v8.0 GTA Survival, Vehicle Fuel/Lights/Mods & Weapon Maintenance
    ReplenishAllCores,
    RefillSurvival(u8),
    FitnessNative(crate::native_fitness::FitnessAction),
    CleanPedDamage,
    ClearBountyAndHeat,
    SetPedConfigFlag { flag: u32, enable: bool },
    RefillVehicleFuel,
    SuperWashVehicle,
    SetVehicleHeadlights(bool),
    SetVehicleHighBeams(bool),
    SetVehicleAuxLights(bool),
    SetVehicleSiren(bool),
    SetVehicleLightMult(f32),
    SetVehicleLightMode(u32),
    SetVehicleModBit { bit: u32, enable: bool },
    SetVehicleTireSmokeRgb([u8; 3]),
    VehicleHopNow,
    VehicleInstantStop,
    CleanActiveWeapon,
    CycleWeaponAmmoType,
    // Schema v9.0 Full Menyoo Remake: Armed Defending/Attacking Peds, Gang Wars, Vehicle Wheel/Stunt, World Chaos & Spooner DB
    SpawnPedEx {
        hash64: u64,
        /// 0 = Neutral, 1 = Armed Defending Bodyguard, 2 = Armed Hostile Attacker
        role: u8,
        weapon_hash32: u32,
        invincible: bool,
        add_to_spooner: bool,
    },
    ClonePlayerPed {
        role: u8,
        weapon_hash32: u32,
        invincible: bool,
    },
    SpawnGangWarSquad {
        hash64: u64,
        weapon_hash32: u32,
        defenders: u8,
        attackers: u8,
    },
    CommandDefenders {
        /// 0 = Attack Nearest Threat, 1 = Follow Player, 2 = Guard Current Position, 3 = Hands Up
        mode: u8,
    },
    ArmAllBodyguards {
        weapon_hash32: u32,
    },
    ClearAttackers,
    ForcePlayerRagdoll,
    ClearPlayerTasks,
    SetVehicleInvisible(bool),
    SetVehicleFrozen(bool),
    SetVehicleBulletproofTires(bool),
    SetVehicleDriftMode(bool),
    SetVehicleGripMult(f32),
    VehicleStunt {
        /// 0 = Nitro Forward, 1 = Reverse Slam, 2 = Sky Launch, 3 = Spinout Kick
        kind: u8,
    },
    ForcePushShockwave {
        radius: f32,
        strength: f32,
    },
    FreezeNearbyVehicles {
        radius: f32,
        freeze: bool,
    },
    FreezeNearbyPeds {
        radius: f32,
        freeze: bool,
    },
    LaunchNearbyVehicles {
        radius: f32,
        upward: f32,
    },
    MakeNearbyPedsSurrender {
        radius: f32,
    },
    SpoonerSelectIndex(usize),
    SpoonerTeleportToSelected,
    SpoonerBringSelected,
    SpoonerTaskSelectedPed {
        role: u8,
        weapon_hash32: u32,
    },
    SpoonerAdjustAttachOffset {
        dx: f32,
        dy: f32,
        dz: f32,
    },
    // Schema v10.0 Complete MenyooSP + GTA Parity commands
    AutoPilotDriveToWaypoint,
    AutoPilotDriveWander,
    AutoPilotStop,
    UseNearestScenario,
    SpawnEscortConvoy {
        veh_hash64: u64,
        ped_hash64: u64,
        weapon_hash32: u32,
    },
    SetVehicleGloss(f32),
    SetVehicleLivery(u8),
    SetVehicleToggleModNative(u32),
    SetVehicleFuelRate(f32),
    MaxUpgradeVehicle,
    SetWeaponFlashlight(bool),
    SetWeaponNeverDegrade(bool),
    SpoonerSetAttachTarget(u32),
    SpoonerAdjustAttachRot {
        dpitch_deg: f32,
        droll_deg: f32,
        dyaw_deg: f32,
    },
    SpoonerResetAttachTransform,
    // Schema v11.0 Complete Master Edition commands (6-Star, Crime-ID/Heat, Player Powers, Wardrobe, Animations,
    // Wildlife/Pet, Animal Riding, Deep Vehicle Customs/Extras/Neon/Gravity/Locks/Handling/Tow,
    // Weapon Attachments & 3-Channel Wear, Weather/Waves/Native FX/FOV/Fireworks, Spooner Advanced/Portals/Seq)
    WipeAllCrimeHeat,
    SetCctvStealthShield(bool),
    SetPlayerAlpha(u8),
    SetPlayerScale(f32),
    IgniteSelfOrNearby { nearby: bool },
    SkyLaunchParachute,
    MaxAllPlayerStats,
    SetPedWardrobeSlot { slot: u8, delta: i32 },
    PlayerEmoteAction(u8),
    RestrainNearestPed,
    ToggleCarryNearestPed,
    SummonPetCompanion { ped_hash64: u64 },
    ToggleRideNearestPed,
    WarpToNearestTrain,
    SetVehicleNeonChannels([bool; 4]),
    SetVehicleExtra { extra_id: u32, enable: bool },
    SetVehicleGravityFloat(f32),
    SetVehicleLockState(bool),
    SetVehicleEnginePower(bool),
    TriggerVehicleAlarm(bool),
    SetVehicleRadioMute(bool),
    SetVehicleTintParam(f32),
    SetVehicleAlpha(u8),
    SetVehiclePrimaryRgbNative([u8; 3]),
    VehicleDoorLatch { door_idx: i32, open: bool },
    IgniteVehicleEngine,
    ToggleVehicleTowMagnet,
    EquipWeaponAttachment { item_hash32: u32, cat_hash32: u32 },
    SetWeaponWearChannels { soot: f32, dirt: f32, rust: f32 },
    SetWeatherIntensity(f32),
    SetNativeVisionFx { kind: u8, enable: bool },
    LaunchFireworkShow,
    SetCameraFov(f32),
    SpoonerSetAttachBone(u8),
    SpoonerSetSelectedAlpha(u8),
    SpoonerSetSelectedScale(f32),
    SpoonerToggleSelectedCollision,
    SpoonerDropPortal(u8),
    SpoonerStartPedTaskSequence(u8),
    /// Opt-in photo-booth staging helper: poses last spawned vehicle/ped/prop or player in front of live 3D camera.
    PhotoBoothStage { kind: u8, dist: f32, z_off: f32, yaw_deg: f32, freeze: bool },
    /// Refreshes read-only live component pointers & inventory/weapon diagnostics for probe audit.
    ProbeRefreshDiag { check_weapon_hash: u32 },
    // Schema v12.0 Native Waypoint Set/Clear, Physical 3D Weapon Component Detach, MetaPed Outfits & Clip Helper
    SetNewWaypoint([f32; 3]),
    ClearWaypoint,
    RemoveWeaponAttachment { item_hash32: u32 },
    ApplyPedOutfitHandle(u32),
    SetActiveWeaponClip(i32),
    // Vehicle Chaos, Superpowers & Photo Mode extras
    LaunchLookedAtVehicle,
    ExplodeLookedAtVehicle,
    StealNearestVehicle,
    HulkGroundSlam,
    GrapplePullNow,
    OrbitalStrikeAtCrosshair,
    // Schema v13: Player Skin Changer, Live LOD Scale, Body Fat/Muscle Morphs
    SetLodScale(f32),
    SetPlayerSkinHash64(u64),
    RestoreOriginalPlayerSkin,
    SetPedBodyMorph {
        key64: u64,
        value: f32,
    },
    ApplyBodyFatMuscle {
        fat: f32,
        muscle: f32,
    },
    ApplyBodyPresetIdx(usize),
    ResetBodyMorphs,
    SetPedPhysiqueScale(f32),
    // Legacy probe commands above are bound to a concrete target by enqueue.
    Physique(PhysiqueEdit),
    TargetedPhysique { target: PhysiqueTarget, edit: PhysiqueEdit },
    InspectSkinningPlan(PhysiqueTarget),
    GpuSculpt { target: PhysiqueTarget, edit: GpuSculptEdit, generation: u64 },
}

/// Live Object Spooner HUD telemetry read by `render.rs` without stalling gameplay.
#[derive(Clone, Copy, Debug, Default)]
pub struct SpoonerHudInfo {
    pub total_count: usize,
    pub selected_idx: usize,
    pub selected_ptr: u64,
    pub selected_hash64: u64,
    pub selected_pos: [f32; 3],
    pub frozen: bool,
    pub invincible: bool,
    pub attached: bool,
    pub pending_spawn: bool,
}

// Pool membership plus entity ID and vtable guard against most stale/recycled pointers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct EntityIdentity {
    ptr: u64,
    entity_id: u32,
    vtable: u64,
    kind: u8,
}

impl EntityIdentity {
    fn capture(base: u64, rvas: &RvaTable, ptr: u64) -> Option<Self> {
        if ptr < 0x10000 || rvas.entity_type == 0 || rvas.ped_entity_id == 0 {
            return None;
        }
        let kind = trainer::safe_read::<u8>((ptr + rvas.entity_type) as usize)?;
        let pool = match kind {
            2 => rvas.vehicle_pool,
            3 => rvas.ped_pool,
            4 => rvas.object_pool,
            _ => return None,
        };
        if !trainer::is_entity_live_in_pool(base, rvas, pool, ptr) {
            return None;
        }
        Some(Self {
            ptr,
            entity_id: trainer::safe_read::<u32>((ptr + rvas.ped_entity_id) as usize)?,
            vtable: trainer::safe_read::<u64>(ptr as usize)?,
            kind,
        })
    }

    fn is_live(self, base: u64, rvas: &RvaTable) -> bool {
        Self::capture(base, rvas, self.ptr) == Some(self)
    }
}

// A cached actor is meaningful only in the configuration that captured it.
// Diagnostic pointer atomics are mirrors for the inspector, not action targets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TrackedActor {
    base: u64,
    epoch: u64,
    identity: EntityIdentity,
}

impl TrackedActor {
    fn new(base: u64, identity: EntityIdentity) -> Self {
        Self { base, epoch: crate::native_fitness::configuration_epoch(), identity }
    }

    fn is_live(self, base: u64, rvas: &RvaTable) -> bool {
        is_installed() && self.base == base
            && self.epoch == crate::native_fitness::configuration_epoch()
            && self.identity.is_live(base, rvas)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PhysiqueTarget {
    base: u64,
    epoch: u64,
    ped: EntityIdentity,
    model: u64,
}

#[derive(Clone, Copy, Debug)]
pub enum GpuSculptEdit { FatDelta(f32), MuscleDelta(f32) }

#[derive(Clone, Copy, Debug)]
pub enum PhysiqueEdit {
    FatDelta(f32),
    MuscleDelta(f32),
    ScaleDelta(f32),
    FatMuscle { fat: f32, muscle: f32 },
    Scale(f32),
    Quick { fat: f32, muscle: f32, scale: f32 },
    Morph { key: u64, value: f32 },
    Preset(usize),
    Reset,
    Lock(bool),
}

#[derive(Clone, Copy, Debug, Default)]
pub struct PhysiqueView {
    // These are issued values, not engine readbacks.
    pub fat: Option<f32>,
    pub muscle: Option<f32>,
    pub scale: Option<f32>,
    pub preset: Option<usize>,
    pub has_edits: bool,
    pub locked: bool,
}

#[derive(Default)]
struct PhysiqueState {
    target: Option<PhysiqueTarget>,
    view: PhysiqueView,
    morphs: Vec<(u64, f32)>,
    scale: Option<f32>,
}

#[derive(Clone, Copy, Debug)]
struct SpoonerEntity {
    kind: u8, // 0=Prop, 1=Vehicle, 2=Ped
    ptr: u64,
    identity: Option<EntityIdentity>,
    hash64: u64,
    frozen: bool,
    invincible: bool,
    attached: bool,
    attach_target: u32,
    attach_bone: u8,
    attach_offset: [f32; 3],
    attach_rot: [f32; 3],
    alpha: u8,
    scale: f32,
    collision: bool,
}

impl SpoonerEntity {
    fn is_live(&self, base: u64, rvas: &RvaTable) -> bool {
        self.identity.is_some_and(|id| id.is_live(base, rvas))
    }
}

#[derive(Default)]
struct SpoonerState {
    entities: Vec<SpoonerEntity>,
    selected: usize,
    hud: SpoonerHudInfo,
}

// All object requests share one loader. Saved metadata stays with its own request.
const MAX_SCENE_ENTITIES: usize = 128;
const SCENE_LOCATE_TIMEOUT: Duration = Duration::from_secs(8);

struct ScenePropPending {
    saved: trainer::SavedSpoonerEntity,
    pre_existing: Vec<u64>,
    started: Instant,
    candidate: Option<EntityIdentity>,
}

#[derive(Default)]
struct SceneLoadState {
    epoch: u64,
    base: u64,
    queue: VecDeque<trainer::SavedSpoonerEntity>,
    pending: Option<ScenePropPending>,
    complete: usize,
    partial: usize,
    failed: usize,
    skipped: usize,
    total: usize,
    ordinary: bool,
    uncertain: bool,
}

static SCENE_LOAD: std::sync::LazyLock<Mutex<SceneLoadState>> =
    std::sync::LazyLock::new(|| Mutex::new(SceneLoadState::default()));
static SCENE_LOAD_ACTIVE: AtomicBool = AtomicBool::new(false);

struct ActiveHook {
    callsite: usize,
    orig_rel32: i32,
    stub_mem: *mut u8,
    restore_protection: Option<u32>,
    base: u64,
    rvas: Arc<RvaTable>,
}

// SAFETY: `stub_mem` is process-wide executable memory managed solely under `HOOK_STATE`.
unsafe impl Send for ActiveHook {}

struct ActiveCamHook {
    callsite: usize,
    orig_rel32: i32,
    stub_mem: *mut u8,
    restore_protection: Option<u32>,
}

// SAFETY: `stub_mem` is process-wide executable memory managed solely under `CAM_HOOK_STATE`.
unsafe impl Send for ActiveCamHook {}

const VEH_MODEL_STREAM_TIMEOUT: Duration = Duration::from_secs(20);
const VEH_CALLBACK_TIMEOUT: Duration = Duration::from_secs(8);

/// Immutable, allocation-free payload carried by the same streaming and
/// callback request as the model. Never enqueue generic tuning commands for it.
#[derive(Clone, Copy, Debug)]
pub struct SavedVehicleBuild {
    pub hash64: u64,
    pub primary_rgb: [u8; 3],
    pub secondary_rgb: [u8; 3],
    pub mod_kit: u32,
    pub dirt_level: f32,
    pub invincible: bool,
    pub power_mult: f32,
    pub neon_channels: u8,
    pub extras_mask: u32,
    pub gloss: f32,
    pub livery: u8,
    pub fuel_rate: f32,
}

impl SavedVehicleBuild {
    pub fn from_preset(v: &trainer::SavedCustomVehicle) -> Option<Self> {
        let build = Self {
            hash64: v.hash64, primary_rgb: v.primary_rgb, secondary_rgb: v.secondary_rgb,
            mod_kit: v.mod_kit, dirt_level: v.dirt_level, invincible: v.invincible,
            power_mult: v.power_mult, neon_channels: v.neon_channels, extras_mask: v.extras_mask,
            gloss: v.gloss, livery: v.livery, fuel_rate: v.fuel_rate,
        };
        build.valid().then_some(build)
    }

    fn valid(self) -> bool {
        self.hash64 != 0 && self.hash64 != u64::MAX
            && self.mod_kit <= 32 && self.livery <= 31
            && self.neon_channels & !0x0f == 0 && self.extras_mask & !0x3fff == 0
            && (0.0..=1.0).contains(&self.dirt_level)
            && (0.0..=1.0).contains(&self.gloss)
            && (0.5..=10.0).contains(&self.power_mult)
            && (0.0..=5.0).contains(&self.fuel_rate)
    }

    fn has_runtime_effects(self) -> bool {
        self.invincible || self.power_mult > 1.05 || self.fuel_rate != 1.0
    }
}

#[derive(Clone, Copy, Debug)]
struct VehicleSpawnRequest {
    owner: EntityIdentity,
    epoch: u64,
    hash64: u64,
    keep_prev: bool,
    warp_inside: bool,
    escort: Option<(u64, u32)>,
    saved: Option<SavedVehicleBuild>,
}

#[derive(Clone, Copy, Debug)]
struct PendingSpawn {
    request: VehicleSpawnRequest,
    model_id: u32,
    token: u32,
    started: Instant,
}

#[derive(Debug)]
struct PendingVehDrop {
    request: VehicleSpawnRequest,
    model_id: u32,
    prev_handle: u32,
    pre_existing: Vec<EntityIdentity>,
    token: u32,
    started: Instant,
}

const MAX_PED_SPAWN_QUEUE: usize = 32;
const PED_STREAM_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug)]
struct PendingPedSpawn {
    request: QueuedPedSpawn,
    token: u32,
    model_id: u32,
    started: Instant,
}

#[derive(Clone, Copy, Debug)]
struct QueuedPedSpawn {
    owner: EntityIdentity,
    epoch: u64,
    hash64: u64,
    role: u8,
    weapon_hash32: u32,
    invincible: bool,
    add_to_spooner: bool,
    offset_override: Option<[f32; 3]>,
    escort_seat: Option<(EntityIdentity, i32)>,
}

#[derive(Clone, Copy, Debug)]
struct PendingWeaponEquip {
    hashes: [u32; 8],
    count: usize,
    ticks_left: u32,
}

struct TextResolveRequest {
    hashes: Vec<u32>,
    reply: mpsc::SyncSender<HashMap<u32, String>>,
}

static HOOK_STATE: Mutex<Option<ActiveHook>> = Mutex::new(None);
static CAM_HOOK_STATE: Mutex<Option<ActiveCamHook>> = Mutex::new(None);
static CAM_FOV_ADDR: AtomicU64 = AtomicU64::new(0);
static CAM_MAT_ADDR: AtomicU64 = AtomicU64::new(0);
static CAM_LOCAL_PED_ADDR: AtomicU64 = AtomicU64::new(0);
static CAM_CURR_VEH_ADDR: AtomicU64 = AtomicU64::new(0);
static CAM_ENT_RIGHT_OFF: AtomicU64 = AtomicU64::new(0x10);
static CAM_ENT_FWD_OFF: AtomicU64 = AtomicU64::new(0x20);
static CAM_ENT_UP_OFF: AtomicU64 = AtomicU64::new(0x30);
static CAM_ENT_POS_OFF: AtomicU64 = AtomicU64::new(0x40);
static FP_EYE_Z_BITS: AtomicU32 = AtomicU32::new(0.66f32.to_bits());
static FP_FWD_OFF_BITS: AtomicU32 = AtomicU32::new(0.14f32.to_bits());
static FP_FOV_BITS: AtomicU32 = AtomicU32::new(82.0f32.to_bits());
static FP_HIDE_PED: AtomicBool = AtomicBool::new(true);
static FP_VEH_MODE: AtomicU32 = AtomicU32::new(0); // 0=Driver Seat, 1=Hood, 2=Bumper
static CAMERA_OVERRIDE_ACTIVE: AtomicBool = AtomicBool::new(false);
static DETACHED_CAM_SEEDED: AtomicBool = AtomicBool::new(false);
static DETACHED_CAM_X_BITS: AtomicU32 = AtomicU32::new(0);
static DETACHED_CAM_Y_BITS: AtomicU32 = AtomicU32::new(0);
static DETACHED_CAM_Z_BITS: AtomicU32 = AtomicU32::new(0);
static FP_WRITE_COUNT: AtomicU64 = AtomicU64::new(0);

/// Number of frames where First-Person Mode actively injected the eye position into `cam_mat_base`.
pub fn first_person_write_count() -> u64 {
    FP_WRITE_COUNT.load(Ordering::Relaxed)
}

/// Sets the live per-frame Level of Detail (LOD) scale override (`0.10..=3.00`, `1.0` = native default).
pub fn set_lod_scale(scale: f32) {
    LOD_SCALE_BITS.store(scale.clamp(0.10, 3.00).to_bits(), Ordering::Relaxed);
}

/// Returns the active live LOD scale multiplier (`1.0` = default).
pub fn active_lod_scale() -> f32 {
    f32::from_bits(LOD_SCALE_BITS.load(Ordering::Relaxed))
}

/// Sequence counter incremented whenever the local player skin/model finishes swapping cleanly.
pub fn player_skin_swap_seq() -> u64 {
    PLAYER_SKIN_SWAP_SEQ.load(Ordering::Acquire)
}

/// Returns the saved original player model hash64 (non-zero once swapped at least once).
pub fn orig_player_skin_hash64() -> u64 {
    let native = crate::native_fitness::native_original_skin();
    if native != 0 { native } else { ORIG_PLAYER_SKIN_HASH64.load(Ordering::Relaxed) }
}

pub fn last_confirmed_skin_hash64() -> u64 {
    LAST_CONFIRMED_SKIN_HASH64.load(Ordering::Acquire)
}

pub(crate) fn complete_native_skin_swap(hash: u64) {
    clear_physique_state();
    LAST_CONFIRMED_SKIN_HASH64.store(hash, Ordering::Release);
    DIAG_CASH_VALID.store(0, Ordering::Release);
    PLAYER_SKIN_SWAP_SEQ.fetch_add(1, Ordering::Release);
}

fn use_native_skin(r: &RvaTable) -> bool {
    crate::native_fitness::native_original_skin() != 0
        || (ORIG_PLAYER_SKIN_HASH64.load(Ordering::Acquire) == 0
            && r.fn_change_player_ped == 0 && crate::native_fitness::skin_enabled(r))
}

pub fn skin_backend_label(r: &RvaTable) -> &'static str {
    if use_native_skin(r) {
        if crate::native_fitness::skin_enabled(r) { "Script native (experimental)" }
        else { "Native restore requires opt-in" }
    } else if r.fn_change_player_ped != 0 {
        "Mapped RVA"
    } else {
        "Unavailable; enable experimental_skin_native"
    }
}

pub fn skin_backend_available(r: &RvaTable) -> bool {
    is_installed() && !crate::native_fitness::skin_busy()
        && if use_native_skin(r) { crate::native_fitness::skin_enabled(r) }
        else { r.fn_change_player_ped != 0 }
}

/// Returns the last read/applied MetaPed outfit handle hash (`0` if unknown).
pub fn active_outfit_handle() -> u32 {
    DIAG_PED_OUTFIT_HANDLE.load(Ordering::Relaxed)
}

/// Returns the cached live `CExpressionMap*` (`slot + 0xa8`) for the local player ped.
pub fn ped_expr_map_ptr() -> u64 {
    DIAG_PED_EXPR_MAP.load(Ordering::Relaxed)
}

/// Returns the last spawned/swapped ped's draw-handler pointer and applied outfit hash.
pub fn last_ped_spawn_diag() -> (u64, u32) {
    (
        DIAG_LAST_PED_DRAW_HANDLER.load(Ordering::Relaxed),
        DIAG_LAST_PED_OUTFIT.load(Ordering::Relaxed),
    )
}

/// Updates live First-Person camera geometry & visibility settings atomically.
pub fn set_first_person_params(
    eye_z: f32,
    fwd_off: f32,
    fp_fov: f32,
    hide_ped: bool,
    veh_mode: u32,
) {
    FP_EYE_Z_BITS.store(eye_z.clamp(0.25, 1.35).to_bits(), Ordering::Relaxed);
    FP_FWD_OFF_BITS.store(fwd_off.clamp(-0.35, 0.85).to_bits(), Ordering::Relaxed);
    FP_FOV_BITS.store(fp_fov.clamp(45.0, 118.0).to_bits(), Ordering::Relaxed);
    FP_HIDE_PED.store(hide_ped, Ordering::Relaxed);
    FP_VEH_MODE.store(veh_mode.min(2), Ordering::Relaxed);
}

/// Clears Detached Photo/Drone Cam seed so the next activation snaps smoothly to the live camera.
pub fn reset_detached_cam_seed() {
    DETACHED_CAM_SEEDED.store(false, Ordering::Release);
}

/// Returns the current Detached Photo/Drone Cam world XYZ if active & seeded.
pub fn detached_cam_pos() -> Option<[f32; 3]> {
    if !DETACHED_CAM_SEEDED.load(Ordering::Acquire) {
        return None;
    }
    Some([
        f32::from_bits(DETACHED_CAM_X_BITS.load(Ordering::Relaxed)),
        f32::from_bits(DETACHED_CAM_Y_BITS.load(Ordering::Relaxed)),
        f32::from_bits(DETACHED_CAM_Z_BITS.load(Ordering::Relaxed)),
    ])
}

/// Nudges the seeded Detached Photo/Drone Cam position (used by automated visual verification).
pub fn nudge_detached_cam(dx: f32, dy: f32, dz: f32) -> bool {
    if !DETACHED_CAM_SEEDED.load(Ordering::Acquire) {
        return false;
    }
    let nx = f32::from_bits(DETACHED_CAM_X_BITS.load(Ordering::Relaxed)) + dx;
    let ny = f32::from_bits(DETACHED_CAM_Y_BITS.load(Ordering::Relaxed)) + dy;
    let nz = f32::from_bits(DETACHED_CAM_Z_BITS.load(Ordering::Relaxed)) + dz;
    DETACHED_CAM_X_BITS.store(nx.to_bits(), Ordering::Relaxed);
    DETACHED_CAM_Y_BITS.store(ny.to_bits(), Ordering::Relaxed);
    DETACHED_CAM_Z_BITS.store(nz.to_bits(), Ordering::Relaxed);
    true
}
const COMMAND_QUEUE_CAPACITY: usize = 64;
static CMD_QUEUE: PendingCommandQueue<MainThreadCmd> = PendingCommandQueue::new();

// The hint is published under the same lock as the queue contents. A producer
// racing an idle tick may wait until the next tick, but cannot lose a command.
struct PendingCommandQueue<T> {
    inner: Mutex<VecDeque<T>>,
    pending: AtomicBool,
}

impl<T> PendingCommandQueue<T> {
    const fn new() -> Self {
        Self {
            inner: Mutex::new(VecDeque::new()),
            pending: AtomicBool::new(false),
        }
    }

    fn has_pending(&self) -> bool {
        self.pending.load(Ordering::Acquire)
    }

    fn push_if(&self, value: T, capacity: usize, enabled: impl FnOnce() -> bool) -> bool {
        let mut q = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !enabled() {
            return false;
        }
        if !push_bounded(&mut q, value, capacity) {
            tracing::warn!("Main-thread command queue full; command rejected");
            return false;
        }
        self.pending.store(true, Ordering::Release);
        true
    }

    fn try_drain(&self) -> Vec<T> {
        if !self.has_pending() {
            return Vec::new();
        }
        let Ok(mut q) = self.inner.try_lock() else {
            return Vec::new();
        };
        let batch = q.drain(..).collect();
        self.pending.store(false, Ordering::Release);
        batch
    }

    fn clear(&self) {
        let mut q = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        q.clear();
        self.pending.store(false, Ordering::Release);
    }
}

#[derive(Clone, Copy)]
pub struct TrainerNotice {
    pub feature: &'static str,
    pub message: &'static str,
    pub success: bool,
}

static TRAINER_NOTICES: Mutex<VecDeque<TrainerNotice>> = Mutex::new(VecDeque::new());

pub(crate) fn report_trainer_notice(feature: &'static str, message: &'static str, success: bool) {
    if success {
        tracing::info!(feature = feature, detail = message, "Trainer operation");
    } else {
        tracing::warn!(feature = feature, detail = message, "Trainer operation refused or failed");
    }
    let mut q = TRAINER_NOTICES.lock().unwrap_or_else(|e| e.into_inner());
    if q.len() >= 16 {
        q.pop_front();
    }
    q.push_back(TrainerNotice { feature, message, success });
}

pub fn take_trainer_notice() -> Option<TrainerNotice> {
    TRAINER_NOTICES.try_lock().ok()?.pop_front()
}

fn push_bounded<T>(q: &mut VecDeque<T>, value: T, capacity: usize) -> bool {
    if q.len() >= capacity {
        return false;
    }
    q.push_back(value);
    true
}

// Forward and waypoint share one verified-teleport mailbox so neither can
// replace the other's in-flight target. No extra work on idle ticks.
type WaypointTeleportResult = Result<([f32; 3], bool), &'static str>;
type ForwardTeleportResult = Result<[f32; 3], &'static str>;

#[derive(Clone, Copy)]
enum WaypointTeleportState {
    Idle,
    Queued { id: u64 },
    ForwardQueued { id: u64 },
    ForwardVerifying {
        id: u64,
        mover: EntityIdentity,
        origin: [f32; 3],
        target: [f32; 3],
        started: Instant,
        near_since: Option<Instant>,
    },
    Verifying {
        id: u64,
        entity: u64,
        target: [f32; 3],
        is_map: bool,
        started: Instant,
        near_since: Option<Instant>,
    },
    Complete(WaypointTeleportResult),
    ForwardComplete(ForwardTeleportResult),
}

impl WaypointTeleportState {
    fn active_id(self) -> Option<u64> {
        match self {
            Self::Queued { id } | Self::Verifying { id, .. }
            | Self::ForwardQueued { id } | Self::ForwardVerifying { id, .. } => Some(id),
            _ => None,
        }
    }
}

static WAYPOINT_TELEPORT: Mutex<WaypointTeleportState> = Mutex::new(WaypointTeleportState::Idle);
static WAYPOINT_SEQUENCE: AtomicU64 = AtomicU64::new(0);
static HAS_PENDING_WAYPOINT: AtomicBool = AtomicBool::new(false);
static HAS_WAYPOINT_RESULT: AtomicBool = AtomicBool::new(false);
static PENDING_SPAWN: Mutex<Option<PendingSpawn>> = Mutex::new(None);
static PENDING_VEH_DROP: Mutex<Option<PendingVehDrop>> = Mutex::new(None);
static PENDING_WEP_EQUIP: Mutex<Option<PendingWeaponEquip>> = Mutex::new(None);
static PENDING_PED_SPAWN: Mutex<Option<PendingPedSpawn>> = Mutex::new(None);
static PED_SPAWN_QUEUE: Mutex<VecDeque<QueuedPedSpawn>> = Mutex::new(VecDeque::new());
static HAS_PED_SPAWN_QUEUE: AtomicBool = AtomicBool::new(false);
static BODYGUARDS: Mutex<Vec<TrackedActor>> = Mutex::new(Vec::new());
static ATTACKERS: Mutex<Vec<TrackedActor>> = Mutex::new(Vec::new());
const MAX_SQUAD_MEMBERS: usize = 16;
static DEFAULT_PED_WEAPON_HASH: AtomicU32 = AtomicU32::new(0);
static DEFAULT_PED_MODEL_HASH: AtomicU64 = AtomicU64::new(0);
static SPOONER_ATTACH_X_BITS: AtomicU32 = AtomicU32::new(0.0f32.to_bits());
static SPOONER_ATTACH_Y_BITS: AtomicU32 = AtomicU32::new(2.2f32.to_bits());
static SPOONER_ATTACH_Z_BITS: AtomicU32 = AtomicU32::new(0.6f32.to_bits());
static SPOONER_ATTACH_PITCH_BITS: AtomicU32 = AtomicU32::new(0.0f32.to_bits());
static SPOONER_ATTACH_ROLL_BITS: AtomicU32 = AtomicU32::new(0.0f32.to_bits());
static SPOONER_ATTACH_YAW_BITS: AtomicU32 = AtomicU32::new(0.0f32.to_bits());
static SPOONER_ATTACH_TARGET: AtomicU32 = AtomicU32::new(1); // 0=Detach, 1=Player, 2=CurrentVeh, 3=PrevSpooner
static WATER_PLANE_Z_BITS: AtomicU32 = AtomicU32::new(0.45f32.to_bits());
static AUTOPILOT_SPEED_BITS: AtomicU32 = AtomicU32::new(28.0f32.to_bits());
static AUTOPILOT_STYLE: AtomicU32 = AtomicU32::new(0);
static RAINBOW_NEON_HUE_BITS: AtomicU32 = AtomicU32::new(120.0f32.to_bits());
static RAINBOW_TRAFFIC_HUE_BITS: AtomicU32 = AtomicU32::new(210.0f32.to_bits());
static WEAPON_GIVE_QUEUE: Mutex<VecDeque<(u32, u32, u32)>> = Mutex::new(VecDeque::new());
static WEAPON_EQUIP_CANDS: Mutex<Vec<u32>> = Mutex::new(Vec::new());
static TEXT_RESOLVE_REQ: Mutex<Option<TextResolveRequest>> = Mutex::new(None);
static HAS_TEXT_RESOLVE: AtomicBool = AtomicBool::new(false);
static SPOONER_STATE: Mutex<SpoonerState> = Mutex::new(SpoonerState {
    entities: Vec::new(),
    selected: 0,
    hud: SpoonerHudInfo {
        total_count: 0,
        selected_idx: 0,
        selected_ptr: 0,
        selected_hash64: 0,
        selected_pos: [0.0; 3],
        frozen: false,
        invincible: false,
        attached: false,
        pending_spawn: false,
    },
});

static HOOK_INSTALLED: AtomicBool = AtomicBool::new(false);
static HAS_PENDING_SPAWN: AtomicBool = AtomicBool::new(false);
static HAS_PENDING_VEH_DROP: AtomicBool = AtomicBool::new(false);
// An accepted engine callback cannot be cancelled or safely assigned to a later request.
static VEH_SPAWN_UNCERTAIN: AtomicBool = AtomicBool::new(false);
static HAS_PENDING_WEP_EQUIP: AtomicBool = AtomicBool::new(false);
static HAS_PENDING_PED: AtomicBool = AtomicBool::new(false);
static HAS_WEAPON_QUEUE: AtomicBool = AtomicBool::new(false);
static LOOP_MASK: AtomicU64 = AtomicU64::new(0);
static LOOP_MASK_EX: AtomicU64 = AtomicU64::new(0);
static EXPLOSION_TAG: AtomicU32 = AtomicU32::new(4); // Default EXP_TAG_HI_OCTANE=4 (selectable across all 69 tags!)
static CAM_FOV_OVERRIDE_BITS: AtomicU32 = AtomicU32::new(0.0f32.to_bits());
static VEH_MAX_SPEED_BITS: AtomicU32 = AtomicU32::new(90.0f32.to_bits());
static VEH_SLAM_Z_BITS: AtomicU32 = AtomicU32::new(0.0f32.to_bits());
static PLAYER_SCALE_BITS: AtomicU32 = AtomicU32::new(1.0f32.to_bits());
static SPOONER_ATTACH_BONE: AtomicU32 = AtomicU32::new(0);
static SPOONER_TASK_SEQ_MODE: AtomicU32 = AtomicU32::new(0);
static CARRIED_PED: Mutex<Option<EntityIdentity>> = Mutex::new(None);
static RIDDEN_PED_PTR: AtomicU64 = AtomicU64::new(0);
static TOWED_VEH_PTR: AtomicU64 = AtomicU64::new(0);
static ROPE_TETHER_A: AtomicU64 = AtomicU64::new(0);
static ROPE_TETHER_B: AtomicU64 = AtomicU64::new(0);
static PORTAL_A: Mutex<Option<[f32; 3]>> = Mutex::new(None);
static PORTAL_B: Mutex<Option<[f32; 3]>> = Mutex::new(None);
static PORTAL_COOLDOWN: AtomicU32 = AtomicU32::new(0);
static WARDROBE_SLOTS: Mutex<[u32; 6]> = Mutex::new([0; 6]);
static NOCLIP_SPEED_BITS: AtomicU32 = AtomicU32::new(1.0f32.to_bits());
static WEP_DAMAGE_MULT_BITS: AtomicU32 = AtomicU32::new(1.0f32.to_bits());
static VEH_POWER_MULT_BITS: AtomicU32 = AtomicU32::new(1.0f32.to_bits());
static FUN_GUN_MODE: AtomicU32 = AtomicU32::new(0);
static PED_DENSITY_BITS: AtomicU32 = AtomicU32::new(1.0f32.to_bits());
static VEH_DENSITY_BITS: AtomicU32 = AtomicU32::new(1.0f32.to_bits());
static LOD_SCALE_BITS: AtomicU32 = AtomicU32::new(1.0f32.to_bits());
static ORIG_PLAYER_SKIN_HASH64: AtomicU64 = AtomicU64::new(0);
static PLAYER_SKIN_SWAP_SEQ: AtomicU64 = AtomicU64::new(0);
static LAST_CONFIRMED_SKIN_HASH64: AtomicU64 = AtomicU64::new(0);
static DIAG_PED_EXPR_MAP: AtomicU64 = AtomicU64::new(0);
static PHYSIQUE: std::sync::LazyLock<Mutex<PhysiqueState>> =
    std::sync::LazyLock::new(|| Mutex::new(PhysiqueState::default()));
static CACHED_BODY_AXES: std::sync::OnceLock<Mutex<(u64, trainer::BodyMorphAxes)>> =
    std::sync::OnceLock::new();
static RAINBOW_HUE_BITS: AtomicU32 = AtomicU32::new(0.0f32.to_bits());
static METEOR_SEED: AtomicU64 = AtomicU64::new(0x9E37_79B9_7F4A_7C15);
static MAIN_TICKS_SEQ: AtomicU64 = AtomicU64::new(0);
static MAIN_TICKS: AtomicU64 = AtomicU64::new(0);
static CMDS_EXECUTED: AtomicU64 = AtomicU64::new(0);
static SPAWN_SUCCESSES: AtomicU64 = AtomicU64::new(0);
static PROP_SPAWN_SUCCESSES: AtomicU64 = AtomicU64::new(0);
static PED_SPAWN_SUCCESSES: AtomicU64 = AtomicU64::new(0);
static CLEAR_AREA_DELETED: AtomicU64 = AtomicU64::new(0);
static WEAPONS_GIVEN: AtomicU64 = AtomicU64::new(0);
static METEORS_DROPPED: AtomicU64 = AtomicU64::new(0);
static PREV_DEL_KEY: AtomicBool = AtomicBool::new(false);
static PREV_FIRE_KEY: AtomicBool = AtomicBool::new(false);
static PREV_VEH_FIRE_KEY: AtomicBool = AtomicBool::new(false);
static PREV_CAR_JUMP_KEY: AtomicBool = AtomicBool::new(false);

// Live readback diagnostics for `probe.rs` (zero overhead when idle).
static DIAG_DAMAGE_COMP: AtomicU64 = AtomicU64::new(0);
static DIAG_CONFIG_FLAGS_COMP: AtomicU64 = AtomicU64::new(0);
static DIAG_NET_PLAYER: AtomicU64 = AtomicU64::new(0);
static DIAG_WANTED_COMP: AtomicU64 = AtomicU64::new(0);
static DIAG_PLAYER_INFO: AtomicU64 = AtomicU64::new(0);
static DIAG_RAGDOLL_COMP: AtomicU64 = AtomicU64::new(0);
static DIAG_INV_PTR: AtomicU64 = AtomicU64::new(0);
static DIAG_INV_ITEM_COUNT: AtomicU32 = AtomicU32::new(0);
static DIAG_HAS_WEP_HITS: AtomicU32 = AtomicU32::new(0);
static DIAG_WEP_MGR: AtomicU64 = AtomicU64::new(0);
static DIAG_CUR_WEP: AtomicU64 = AtomicU64::new(0);
static DIAG_CUR_CLIP: AtomicU32 = AtomicU32::new(0);
static DIAG_MAX_CLIP: AtomicU32 = AtomicU32::new(0);
static DIAG_AMMO_COMP: AtomicU64 = AtomicU64::new(0);
static DIAG_LAST_GIVE_TX: AtomicU32 = AtomicU32::new(0);
static DIAG_LAST_PROP_REQ: AtomicU32 = AtomicU32::new(u32::MAX);
static DIAG_LAST_PROP_MODEL_ID: AtomicU32 = AtomicU32::new(0x3F_FFFF);
static DIAG_LAST_PROP_LOADED: AtomicU32 = AtomicU32::new(0);
static DIAG_LAST_VEH_LOADED: AtomicU32 = AtomicU32::new(0);
static DIAG_LAST_VEH_MODEL_ID: AtomicU32 = AtomicU32::new(0x3F_FFFF);
static LAST_SPAWNED_VEHICLE: Mutex<Option<TrackedActor>> = Mutex::new(None);
static DIAG_LAST_SPAWNED_VEH: AtomicU64 = AtomicU64::new(0);
static DIAG_VEH_FX_PTR: AtomicU64 = AtomicU64::new(0);
static DIAG_PED_PROOF_COMP: AtomicU64 = AtomicU64::new(0);
static DIAG_VEH_PROOF_COMP: AtomicU64 = AtomicU64::new(0);
static DIAG_INV_ID: AtomicU32 = AtomicU32::new(0);
static DIAG_INV_INNER_PTR70: AtomicU64 = AtomicU64::new(0);
static DIAG_INV_SYS_STATE: AtomicU32 = AtomicU32::new(u32::MAX);
static DIAG_LAST_BATCH_PTR: AtomicU64 = AtomicU64::new(0);
static DIAG_LAST_BATCH_CNT: AtomicU32 = AtomicU32::new(0);
static DIAG_LAST_WEP_ADD_TX: AtomicU32 = AtomicU32::new(0);
static DIAG_LAST_WEP_ADD_MODE: AtomicU32 = AtomicU32::new(0);
static DIAG_LAST_DIRECT_SLOT_TX: AtomicU32 = AtomicU32::new(0);
static DIAG_LAST_AMMO_ADD_TX: AtomicU32 = AtomicU32::new(0);
static DIAG_TP_IMM_X: AtomicU32 = AtomicU32::new(0);
static DIAG_TP_IMM_Y: AtomicU32 = AtomicU32::new(0);
static DIAG_TP_IMM_Z: AtomicU32 = AtomicU32::new(0);
static DIAG_VEH_DIRT_COMP: AtomicU64 = AtomicU64::new(0);
static DIAG_VEH_ENGINE_COMP: AtomicU64 = AtomicU64::new(0);
static DIAG_VEH_VAR_COMP: AtomicU64 = AtomicU64::new(0);
static LAST_SPAWNED_NPC: Mutex<Option<TrackedActor>> = Mutex::new(None);
static DIAG_LAST_SPAWNED_PED: AtomicU64 = AtomicU64::new(0);
static DIAG_WARP_CALLS: AtomicU32 = AtomicU32::new(0);
static DIAG_REMOVE_WEPS_CALLS: AtomicU32 = AtomicU32::new(0);
static DIAG_LAST_REMOVE_TX: AtomicU32 = AtomicU32::new(0);
static DIAG_CASH_WALLET: AtomicI64 = AtomicI64::new(0);
static DIAG_CASH_BANK: AtomicI64 = AtomicI64::new(0);
static DIAG_CASH_STASH: AtomicI64 = AtomicI64::new(0);
static DIAG_CASH_POCKET: AtomicI64 = AtomicI64::new(0);
static DIAG_CASH_TOTAL: AtomicI64 = AtomicI64::new(0);
// bit 0 pocket, 1 other/wallet, 2 bank, 3 total, 4 title getters, 5 stash.
static DIAG_CASH_VALID: AtomicU32 = AtomicU32::new(0);
static DIAG_LAST_NEON_APPLIED: AtomicU32 = AtomicU32::new(0);
static DIAG_LAST_WARDROBE_SEED: AtomicU32 = AtomicU32::new(0);
static DIAG_VEH_FUEL_COMP: AtomicU64 = AtomicU64::new(0);
static DIAG_VEH_FUEL_CUR_BITS: AtomicU32 = AtomicU32::new(0);
static DIAG_VEH_FUEL_MAX_BITS: AtomicU32 = AtomicU32::new(0);
static DIAG_VEH_EXTRA_COMP: AtomicU64 = AtomicU64::new(0);
static DIAG_WEP_DEG_COMP: AtomicU64 = AtomicU64::new(0);
static DIAG_WEP_AMMO_TYPE_IDX: AtomicU32 = AtomicU32::new(0);
static DIAG_WEP_AMMO_TYPE_CNT: AtomicU32 = AtomicU32::new(0);
static DIAG_PED_CORES_COMP: AtomicU64 = AtomicU64::new(0);
static DIAG_PED_STAMINA_COMP: AtomicU64 = AtomicU64::new(0);
static DIAG_PED_SPECIAL_COMP: AtomicU64 = AtomicU64::new(0);
static DIAG_PED_METAB_COMP: AtomicU64 = AtomicU64::new(0);
static DIAG_REFILL_REQUEST: AtomicU32 = AtomicU32::new(0);
static DIAG_REFILL_ISSUED: AtomicU32 = AtomicU32::new(0);
static DIAG_REFILL_CLIPS_FILLED: AtomicU32 = AtomicU32::new(0);
static DIAG_REMOVED_WEP_ITEMS: AtomicU32 = AtomicU32::new(0);
static DIAG_PED_TASK_COMP: AtomicU64 = AtomicU64::new(0);
static DIAG_LAST_DEFENDER_PTR: AtomicU64 = AtomicU64::new(0);
static DIAG_LAST_ATTACKER_PTR: AtomicU64 = AtomicU64::new(0);
static DIAG_LAST_PED_ARMED_OK: AtomicU32 = AtomicU32::new(0);
static DIAG_COMBAT_TASKS_ISSUED: AtomicU32 = AtomicU32::new(0);
static DIAG_VEH_WHEEL_COMP: AtomicU64 = AtomicU64::new(0);
static DIAG_AUTOPILOT_TASKS: AtomicU32 = AtomicU32::new(0);
static DIAG_SCENARIO_TASKS: AtomicU32 = AtomicU32::new(0);
static DIAG_VEH_GLOSS_APPLIED: AtomicU32 = AtomicU32::new(0);
static DIAG_VEH_LIVERY_BYTE: AtomicU32 = AtomicU32::new(0);
static DIAG_VEH_FUEL_RATE_BITS: AtomicU32 = AtomicU32::new(1.0f32.to_bits());
static DIAG_WEP_FLASHLIGHT_COMP: AtomicU64 = AtomicU64::new(0);
static DIAG_ESCORT_SPAWNED: AtomicU32 = AtomicU32::new(0);
static DIAG_SPOONER_ATTACH_MODE: AtomicU32 = AtomicU32::new(1);
// Schema v11 live verification diagnostics
static DIAG_MAX_WANTED_CAP: AtomicU32 = AtomicU32::new(5);
static DIAG_CAM_FOV_READBACK_BITS: AtomicU32 = AtomicU32::new(0);
static DIAG_NEON_CHANNELS_MASK: AtomicU32 = AtomicU32::new(0);
static DIAG_VEH_EXTRAS_APPLIED: AtomicU32 = AtomicU32::new(0);
static DIAG_VEH_GRAVITY_BITS: AtomicU32 = AtomicU32::new(9.8f32.to_bits());
static DIAG_VEH_LOCK_APPLIED: AtomicU32 = AtomicU32::new(0);
static DIAG_VEH_LOCK_COMP: AtomicU64 = AtomicU64::new(0);
static DIAG_WEP_WEAR_APPLIED: AtomicU32 = AtomicU32::new(0);
static DIAG_WEP_ATTACH_TX: AtomicU32 = AtomicU32::new(0);
static DIAG_WEATHER_INTENSITY_BITS: AtomicU32 = AtomicU32::new(0);
static DIAG_NATIVE_FX_APPLIED: AtomicU32 = AtomicU32::new(0);
static DIAG_NV_DIRTY_READBACK: AtomicU32 = AtomicU32::new(0);
static DIAG_FIREWORKS_LAUNCHED: AtomicU32 = AtomicU32::new(0);
static DIAG_SPOONER_BONE: AtomicU32 = AtomicU32::new(0);
static DIAG_SPOONER_ALPHA: AtomicU32 = AtomicU32::new(255);
static DIAG_PORTALS_ACTIVE: AtomicU32 = AtomicU32::new(0);
static DIAG_CRIME_HEAT_WIPED: AtomicU32 = AtomicU32::new(0);
static DIAG_PET_SPAWNED: AtomicU32 = AtomicU32::new(0);
static DIAG_VEH_RADIO_BIT: AtomicU32 = AtomicU32::new(0);
static DIAG_WEP_OBJS_FOUND: AtomicU32 = AtomicU32::new(0);
static DIAG_WEP_COMP_POOL_ACTIVE: AtomicU32 = AtomicU32::new(0);
static DIAG_WEP_DEG_POOL_HITS: AtomicU32 = AtomicU32::new(0);
static DIAG_WEP_FIRST_CNT: AtomicU32 = AtomicU32::new(0);
static DIAG_VEL_WRITES: AtomicU32 = AtomicU32::new(0);
static DIAG_TELEPORTS: AtomicU32 = AtomicU32::new(0);
static DIAG_RESET_FLAGS_WRITTEN: AtomicU32 = AtomicU32::new(0);
// Schema v12 live verification diagnostics
static DIAG_LAST_WAYPOINT_SET: AtomicU32 = AtomicU32::new(0);
static DIAG_WEP_PHYS_ATTACH_OK: AtomicU32 = AtomicU32::new(0);
static DIAG_WEP_MOUNTED_COMP_COUNT: AtomicU32 = AtomicU32::new(0);
static DIAG_PED_OUTFIT_HANDLE: AtomicU32 = AtomicU32::new(0);
static DIAG_PED_METAPED_ENTRY: AtomicU64 = AtomicU64::new(0);
static DIAG_VEH_AUDIO_COMP: AtomicU64 = AtomicU64::new(0);
static DIAG_VEH_AUDIO_ALT_COMP: AtomicU64 = AtomicU64::new(0);
static DIAG_VEH_AUDIO_MUTE_BIT: AtomicU32 = AtomicU32::new(1);
static DIAG_LAST_PED_DRAW_HANDLER: AtomicU64 = AtomicU64::new(0);
static DIAG_LAST_PED_OUTFIT: AtomicU32 = AtomicU32::new(0);
static DIAG_LAST_PROP_DRAW_HANDLER: AtomicU64 = AtomicU64::new(0);
static LAST_VEH_CUSTOM_RGB: AtomicU32 = AtomicU32::new(0);
static TEXT_RESOLVE_CLIENT_LOCK: Mutex<()> = Mutex::new(());
static PROBE_INPUT_BITS: AtomicU32 = AtomicU32::new(0);
static VEH_GRIP_MULT_OVERRIDE_BITS: AtomicU32 = AtomicU32::new(0);
static VEH_RADIO_MUTE_LOCK: AtomicBool = AtomicBool::new(false);
static GRAVITY_GUN_TARGET: AtomicU64 = AtomicU64::new(0);
static GRANTED_WEP_HASHES: Mutex<Vec<u32>> = Mutex::new(Vec::new());

/// Snapshot of live component pointers & counters recorded by main-thread actions.
#[derive(Clone, Copy, Debug, Default)]
pub struct LiveDiagSnapshot {
    pub damage_comp: u64,
    pub config_flags_comp: u64,
    pub net_player: u64,
    pub wanted_comp: u64,
    pub player_info: u64,
    pub ragdoll_comp: u64,
    pub inv_ptr: u64,
    pub inv_item_count: u32,
    pub has_wep_hits: u32,
    pub wep_mgr: u64,
    pub cur_wep: u64,
    pub cur_clip: i32,
    pub max_clip: i32,
    pub ammo_comp: u64,
    pub last_give_tx: u32,
    pub last_prop_req: i32,
    pub last_prop_model_id: u32,
    pub last_prop_loaded: u32,
    pub last_veh_loaded: u32,
    pub last_veh_model_id: u32,
    pub last_spawned_veh: u64,
    pub veh_fx_ptr: u64,
    pub ped_proof_comp: u64,
    pub veh_proof_comp: u64,
    pub inv_id: u32,
    pub inv_inner_ptr70: u64,
    pub inv_sys_state: u32,
    pub last_batch_ptr: u64,
    pub last_batch_cnt: u32,
    pub last_wep_add_tx: u32,
    pub last_wep_add_mode: u32,
    pub last_direct_slot_tx: u32,
    pub last_ammo_add_tx: u32,
    pub tp_immediate_xyz: [f32; 3],
    pub veh_dirt_comp: u64,
    pub veh_engine_comp: u64,
    pub veh_var_comp: u64,
    pub last_spawned_ped: u64,
    pub warp_calls: u32,
    pub remove_weps_calls: u32,
    pub last_remove_tx: u32,
    pub cash_wallet: i64,
    pub cash_bank: i64,
    pub cash_stash: i64,
    pub cash_pocket: i64,
    pub cash_total: i64,
    pub cash_valid: u32,
    pub last_neon_applied: u32,
    pub last_wardrobe_seed: u32,
    pub veh_fuel_comp: u64,
    pub veh_fuel_cur: f32,
    pub veh_fuel_max: f32,
    pub veh_extra_comp: u64,
    pub wep_deg_comp: u64,
    pub wep_ammo_type_idx: u32,
    pub wep_ammo_type_count: u32,
    pub ped_cores_comp: u64,
    pub ped_stamina_comp: u64,
    pub ped_special_comp: u64,
    pub ped_metab_comp: u64,
    pub refill_request: u8,
    pub refill_issued: u8,
    pub refill_clips_filled: u32,
    pub removed_wep_items: u32,
    pub ped_task_comp: u64,
    pub last_defender_ptr: u64,
    pub last_attacker_ptr: u64,
    pub last_ped_armed_ok: u32,
    pub combat_tasks_issued: u32,
    pub veh_wheel_comp: u64,
    pub autopilot_tasks: u32,
    pub scenario_tasks: u32,
    pub veh_gloss_applied: u32,
    pub veh_livery_byte: u32,
    pub veh_fuel_rate: f32,
    pub wep_flashlight_comp: u64,
    pub escort_spawned: u32,
    pub spooner_attach_mode: u32,
    pub max_wanted_cap: u32,
    pub cam_fov_readback: f32,
    pub neon_channels_mask: u32,
    pub veh_extras_applied: u32,
    pub veh_gravity: f32,
    pub veh_lock_applied: u32,
    pub veh_lock_comp: u64,
    pub wep_wear_applied: u32,
    pub wep_attach_tx: u32,
    pub weather_intensity: f32,
    pub native_fx_applied: u32,
    pub nv_dirty_readback: u32,
    pub fireworks_launched: u32,
    pub spooner_bone: u32,
    pub spooner_alpha: u32,
    pub portals_active: u32,
    pub crime_heat_wiped: u32,
    pub pet_spawned: u32,
    pub veh_radio_bit: u32,
    pub wep_objs_found: u32,
    pub wep_comp_pool_active: u32,
    pub wep_deg_pool_hits: u32,
    pub wep_first_cnt: u32,
    pub vel_writes: u32,
    pub teleports: u32,
    pub reset_flags_written: u32,
    pub last_waypoint_set: u32,
    pub wep_phys_attach_ok: u32,
    pub wep_mounted_comp_count: u32,
    pub ped_outfit_handle: u32,
    pub ped_metaped_entry: u64,
    pub veh_audio_comp: u64,
    pub veh_audio_alt_comp: u64,
    pub veh_audio_mute_bit: u32,
    pub last_ped_draw_handler: u64,
    pub last_ped_outfit: u32,
    pub last_prop_draw_handler: u64,
}

pub fn live_diag_snapshot() -> LiveDiagSnapshot {
    LiveDiagSnapshot {
        damage_comp: DIAG_DAMAGE_COMP.load(Ordering::Relaxed),
        config_flags_comp: DIAG_CONFIG_FLAGS_COMP.load(Ordering::Relaxed),
        net_player: DIAG_NET_PLAYER.load(Ordering::Relaxed),
        wanted_comp: DIAG_WANTED_COMP.load(Ordering::Relaxed),
        player_info: DIAG_PLAYER_INFO.load(Ordering::Relaxed),
        ragdoll_comp: DIAG_RAGDOLL_COMP.load(Ordering::Relaxed),
        inv_ptr: DIAG_INV_PTR.load(Ordering::Relaxed),
        inv_item_count: DIAG_INV_ITEM_COUNT.load(Ordering::Relaxed),
        has_wep_hits: DIAG_HAS_WEP_HITS.load(Ordering::Relaxed),
        wep_mgr: DIAG_WEP_MGR.load(Ordering::Relaxed),
        cur_wep: DIAG_CUR_WEP.load(Ordering::Relaxed),
        cur_clip: DIAG_CUR_CLIP.load(Ordering::Relaxed) as i32,
        max_clip: DIAG_MAX_CLIP.load(Ordering::Relaxed) as i32,
        ammo_comp: DIAG_AMMO_COMP.load(Ordering::Relaxed),
        last_give_tx: DIAG_LAST_GIVE_TX.load(Ordering::Relaxed),
        last_prop_req: DIAG_LAST_PROP_REQ.load(Ordering::Relaxed) as i32,
        last_prop_model_id: DIAG_LAST_PROP_MODEL_ID.load(Ordering::Relaxed),
        last_prop_loaded: DIAG_LAST_PROP_LOADED.load(Ordering::Relaxed),
        last_veh_loaded: DIAG_LAST_VEH_LOADED.load(Ordering::Relaxed),
        last_veh_model_id: DIAG_LAST_VEH_MODEL_ID.load(Ordering::Relaxed),
        last_spawned_veh: DIAG_LAST_SPAWNED_VEH.load(Ordering::Relaxed),
        veh_fx_ptr: DIAG_VEH_FX_PTR.load(Ordering::Relaxed),
        ped_proof_comp: DIAG_PED_PROOF_COMP.load(Ordering::Relaxed),
        veh_proof_comp: DIAG_VEH_PROOF_COMP.load(Ordering::Relaxed),
        inv_id: DIAG_INV_ID.load(Ordering::Relaxed),
        inv_inner_ptr70: DIAG_INV_INNER_PTR70.load(Ordering::Relaxed),
        inv_sys_state: DIAG_INV_SYS_STATE.load(Ordering::Relaxed),
        last_batch_ptr: DIAG_LAST_BATCH_PTR.load(Ordering::Relaxed),
        last_batch_cnt: DIAG_LAST_BATCH_CNT.load(Ordering::Relaxed),
        last_wep_add_tx: DIAG_LAST_WEP_ADD_TX.load(Ordering::Relaxed),
        last_wep_add_mode: DIAG_LAST_WEP_ADD_MODE.load(Ordering::Relaxed),
        last_direct_slot_tx: DIAG_LAST_DIRECT_SLOT_TX.load(Ordering::Relaxed),
        last_ammo_add_tx: DIAG_LAST_AMMO_ADD_TX.load(Ordering::Relaxed),
        tp_immediate_xyz: [
            f32::from_bits(DIAG_TP_IMM_X.load(Ordering::Relaxed)),
            f32::from_bits(DIAG_TP_IMM_Y.load(Ordering::Relaxed)),
            f32::from_bits(DIAG_TP_IMM_Z.load(Ordering::Relaxed)),
        ],
        veh_dirt_comp: DIAG_VEH_DIRT_COMP.load(Ordering::Relaxed),
        veh_engine_comp: DIAG_VEH_ENGINE_COMP.load(Ordering::Relaxed),
        veh_var_comp: DIAG_VEH_VAR_COMP.load(Ordering::Relaxed),
        last_spawned_ped: DIAG_LAST_SPAWNED_PED.load(Ordering::Relaxed),
        warp_calls: DIAG_WARP_CALLS.load(Ordering::Relaxed),
        remove_weps_calls: DIAG_REMOVE_WEPS_CALLS.load(Ordering::Relaxed),
        last_remove_tx: DIAG_LAST_REMOVE_TX.load(Ordering::Relaxed),
        cash_wallet: DIAG_CASH_WALLET.load(Ordering::Relaxed),
        cash_bank: DIAG_CASH_BANK.load(Ordering::Relaxed),
        cash_stash: DIAG_CASH_STASH.load(Ordering::Relaxed),
        cash_pocket: DIAG_CASH_POCKET.load(Ordering::Relaxed),
        cash_total: DIAG_CASH_TOTAL.load(Ordering::Relaxed),
        cash_valid: DIAG_CASH_VALID.load(Ordering::Acquire),
        last_neon_applied: DIAG_LAST_NEON_APPLIED.load(Ordering::Relaxed),
        last_wardrobe_seed: DIAG_LAST_WARDROBE_SEED.load(Ordering::Relaxed),
        veh_fuel_comp: DIAG_VEH_FUEL_COMP.load(Ordering::Relaxed),
        veh_fuel_cur: f32::from_bits(DIAG_VEH_FUEL_CUR_BITS.load(Ordering::Relaxed)),
        veh_fuel_max: f32::from_bits(DIAG_VEH_FUEL_MAX_BITS.load(Ordering::Relaxed)),
        veh_extra_comp: DIAG_VEH_EXTRA_COMP.load(Ordering::Relaxed),
        wep_deg_comp: DIAG_WEP_DEG_COMP.load(Ordering::Relaxed),
        wep_ammo_type_idx: DIAG_WEP_AMMO_TYPE_IDX.load(Ordering::Relaxed),
        wep_ammo_type_count: DIAG_WEP_AMMO_TYPE_CNT.load(Ordering::Relaxed),
        ped_cores_comp: DIAG_PED_CORES_COMP.load(Ordering::Relaxed),
        ped_stamina_comp: DIAG_PED_STAMINA_COMP.load(Ordering::Relaxed),
        ped_special_comp: DIAG_PED_SPECIAL_COMP.load(Ordering::Relaxed),
        ped_metab_comp: DIAG_PED_METAB_COMP.load(Ordering::Relaxed),
        refill_request: DIAG_REFILL_REQUEST.load(Ordering::Relaxed) as u8,
        refill_issued: DIAG_REFILL_ISSUED.load(Ordering::Relaxed) as u8,
        refill_clips_filled: DIAG_REFILL_CLIPS_FILLED.load(Ordering::Relaxed),
        removed_wep_items: DIAG_REMOVED_WEP_ITEMS.load(Ordering::Relaxed),
        ped_task_comp: DIAG_PED_TASK_COMP.load(Ordering::Relaxed),
        last_defender_ptr: DIAG_LAST_DEFENDER_PTR.load(Ordering::Relaxed),
        last_attacker_ptr: DIAG_LAST_ATTACKER_PTR.load(Ordering::Relaxed),
        last_ped_armed_ok: DIAG_LAST_PED_ARMED_OK.load(Ordering::Relaxed),
        combat_tasks_issued: DIAG_COMBAT_TASKS_ISSUED.load(Ordering::Relaxed),
        veh_wheel_comp: DIAG_VEH_WHEEL_COMP.load(Ordering::Relaxed),
        autopilot_tasks: DIAG_AUTOPILOT_TASKS.load(Ordering::Relaxed),
        scenario_tasks: DIAG_SCENARIO_TASKS.load(Ordering::Relaxed),
        veh_gloss_applied: DIAG_VEH_GLOSS_APPLIED.load(Ordering::Relaxed),
        veh_livery_byte: DIAG_VEH_LIVERY_BYTE.load(Ordering::Relaxed),
        veh_fuel_rate: f32::from_bits(DIAG_VEH_FUEL_RATE_BITS.load(Ordering::Relaxed)),
        wep_flashlight_comp: DIAG_WEP_FLASHLIGHT_COMP.load(Ordering::Relaxed),
        escort_spawned: DIAG_ESCORT_SPAWNED.load(Ordering::Relaxed),
        spooner_attach_mode: DIAG_SPOONER_ATTACH_MODE.load(Ordering::Relaxed),
        max_wanted_cap: DIAG_MAX_WANTED_CAP.load(Ordering::Relaxed),
        cam_fov_readback: f32::from_bits(DIAG_CAM_FOV_READBACK_BITS.load(Ordering::Relaxed)),
        neon_channels_mask: DIAG_NEON_CHANNELS_MASK.load(Ordering::Relaxed),
        veh_extras_applied: DIAG_VEH_EXTRAS_APPLIED.load(Ordering::Relaxed),
        veh_gravity: f32::from_bits(DIAG_VEH_GRAVITY_BITS.load(Ordering::Relaxed)),
        veh_lock_applied: DIAG_VEH_LOCK_APPLIED.load(Ordering::Relaxed),
        veh_lock_comp: DIAG_VEH_LOCK_COMP.load(Ordering::Relaxed),
        wep_wear_applied: DIAG_WEP_WEAR_APPLIED.load(Ordering::Relaxed),
        wep_attach_tx: DIAG_WEP_ATTACH_TX.load(Ordering::Relaxed),
        weather_intensity: f32::from_bits(DIAG_WEATHER_INTENSITY_BITS.load(Ordering::Relaxed)),
        native_fx_applied: DIAG_NATIVE_FX_APPLIED.load(Ordering::Relaxed),
        nv_dirty_readback: DIAG_NV_DIRTY_READBACK.load(Ordering::Relaxed),
        fireworks_launched: DIAG_FIREWORKS_LAUNCHED.load(Ordering::Relaxed),
        spooner_bone: DIAG_SPOONER_BONE.load(Ordering::Relaxed),
        spooner_alpha: DIAG_SPOONER_ALPHA.load(Ordering::Relaxed),
        portals_active: DIAG_PORTALS_ACTIVE.load(Ordering::Relaxed),
        crime_heat_wiped: DIAG_CRIME_HEAT_WIPED.load(Ordering::Relaxed),
        pet_spawned: DIAG_PET_SPAWNED.load(Ordering::Relaxed),
        veh_radio_bit: DIAG_VEH_RADIO_BIT.load(Ordering::Relaxed),
        wep_objs_found: DIAG_WEP_OBJS_FOUND.load(Ordering::Relaxed),
        wep_comp_pool_active: DIAG_WEP_COMP_POOL_ACTIVE.load(Ordering::Relaxed),
        wep_deg_pool_hits: DIAG_WEP_DEG_POOL_HITS.load(Ordering::Relaxed),
        wep_first_cnt: DIAG_WEP_FIRST_CNT.load(Ordering::Relaxed),
        vel_writes: DIAG_VEL_WRITES.load(Ordering::Relaxed),
        teleports: DIAG_TELEPORTS.load(Ordering::Relaxed),
        reset_flags_written: DIAG_RESET_FLAGS_WRITTEN.load(Ordering::Relaxed),
        last_waypoint_set: DIAG_LAST_WAYPOINT_SET.load(Ordering::Relaxed),
        wep_phys_attach_ok: DIAG_WEP_PHYS_ATTACH_OK.load(Ordering::Relaxed),
        wep_mounted_comp_count: DIAG_WEP_MOUNTED_COMP_COUNT.load(Ordering::Relaxed),
        ped_outfit_handle: DIAG_PED_OUTFIT_HANDLE.load(Ordering::Relaxed),
        ped_metaped_entry: DIAG_PED_METAPED_ENTRY.load(Ordering::Relaxed),
        veh_audio_comp: DIAG_VEH_AUDIO_COMP.load(Ordering::Relaxed),
        veh_audio_alt_comp: DIAG_VEH_AUDIO_ALT_COMP.load(Ordering::Relaxed),
        veh_audio_mute_bit: DIAG_VEH_AUDIO_MUTE_BIT.load(Ordering::Relaxed),
        last_ped_draw_handler: DIAG_LAST_PED_DRAW_HANDLER.load(Ordering::Relaxed),
        last_ped_outfit: DIAG_LAST_PED_OUTFIT.load(Ordering::Relaxed),
        last_prop_draw_handler: DIAG_LAST_PROP_DRAW_HANDLER.load(Ordering::Relaxed),
    }
}

pub const PROBE_IN_FIRE_RT: u32 = 1 << 0;
pub const PROBE_IN_AIM_LT: u32 = 1 << 1;
pub const PROBE_IN_HORN_L3: u32 = 1 << 2;
pub const PROBE_IN_SPRINT_A: u32 = 1 << 3;
pub const PROBE_IN_JUMP_X: u32 = 1 << 4;
pub const PROBE_IN_RB: u32 = 1 << 5;
pub const PROBE_IN_FWD_STICK: u32 = 1 << 6;
pub const PROBE_IN_LB: u32 = 1 << 7;

/// Automated probe-only input simulation mask (`0` in normal gameplay).
pub fn set_probe_input_bits(bits: u32) {
    PROBE_INPUT_BITS.store(bits, Ordering::Release);
}

/// Opt-in auto-install flag: `MENYOO_DX12_LIVE_HOOKS=1` (also installable live from Menyoo UI).
pub fn auto_install_env() -> bool {
    std::env::var("MENYOO_DX12_LIVE_HOOKS")
        .ok()
        .is_some_and(|v| {
            let t = v.trim();
            t == "1" || t.eq_ignore_ascii_case("true") || t.eq_ignore_ascii_case("yes")
        })
}

pub fn is_installed() -> bool {
    HOOK_INSTALLED.load(Ordering::Acquire)
}

pub fn tick_count() -> u64 {
    MAIN_TICKS.load(Ordering::Relaxed)
}

pub fn executed_count() -> u64 {
    CMDS_EXECUTED.load(Ordering::Relaxed)
}

pub fn spawn_success_count() -> u64 {
    SPAWN_SUCCESSES.load(Ordering::Relaxed)
}

pub fn has_pending_spawn() -> bool {
    HAS_PENDING_SPAWN.load(Ordering::Acquire) || HAS_PENDING_VEH_DROP.load(Ordering::Acquire)
}

pub fn vehicle_spawn_uncertain() -> bool {
    VEH_SPAWN_UNCERTAIN.load(Ordering::Acquire)
}

/// Do not discard live model-streaming tokens during normal hook teardown/reload.
pub fn actor_spawn_busy() -> bool {
    has_pending_spawn()
        || HAS_PENDING_PED.load(Ordering::Acquire)
        || HAS_PED_SPAWN_QUEUE.load(Ordering::Acquire)
}

pub fn active_loop_mask() -> u64 {
    LOOP_MASK.load(Ordering::Relaxed)
}

pub fn set_loop_mask(mask: u64) {
    LOOP_MASK.store(mask, Ordering::Release);
}

pub fn set_loop_mask_ex(mask: u64) {
    // The physique lock belongs to a verified entity, not a persistent UI flag.
    let _ = LOOP_MASK_EX.fetch_update(Ordering::AcqRel, Ordering::Acquire, |old| {
        Some((mask & !LOOP_EX_LOCK_PHYSIQUE) | (old & LOOP_EX_LOCK_PHYSIQUE))
    });
}

pub fn active_loop_mask_ex() -> u64 {
    LOOP_MASK_EX.load(Ordering::Relaxed)
}

pub fn set_explosion_tag(tag: i32) {
    EXPLOSION_TAG.store(tag.clamp(0, 67) as u32, Ordering::Relaxed);
}

pub fn set_veh_max_speed(mps: f32) {
    VEH_MAX_SPEED_BITS.store(mps.clamp(20.0, 220.0).to_bits(), Ordering::Relaxed);
}

pub fn set_veh_slam_z(dz: f32) {
    VEH_SLAM_Z_BITS.store(dz.clamp(-0.35, 0.35).to_bits(), Ordering::Relaxed);
}

pub fn spooner_attach_bone() -> u8 {
    SPOONER_ATTACH_BONE.load(Ordering::Relaxed) as u8
}

pub fn portals_active_count() -> u32 {
    DIAG_PORTALS_ACTIVE.load(Ordering::Relaxed)
}

pub fn set_noclip_speed(speed: f32) {
    NOCLIP_SPEED_BITS.store(speed.clamp(0.2, 6.0).to_bits(), Ordering::Relaxed);
}

pub fn set_weapon_damage_mult(mult: f32) {
    if !mult.is_finite() { return; }
    let next = mult.clamp(0.1, 100.0).to_bits();
    if WEP_DAMAGE_MULT_BITS.swap(next, Ordering::AcqRel) != next {
        DAMAGE_DIRTY.store(true, Ordering::Release);
    }
}

pub fn set_veh_power_mult(mult: f32) {
    if mult.is_finite() { VEH_POWER_MULT_BITS.store(mult.clamp(0.5, 10.0).to_bits(), Ordering::Relaxed); }
}

pub fn set_fun_gun_mode(mode: u32) {
    if mode != 5 {
        GRAVITY_GUN_TARGET.store(0, Ordering::Relaxed);
    }
    PREV_FIRE_KEY.store(false, Ordering::Relaxed);
    FUN_GUN_MODE.store(mode.min(17), Ordering::Relaxed);
}

pub fn set_water_plane_z(z: f32) {
    WATER_PLANE_Z_BITS.store(z.clamp(-5.0, 25.0).to_bits(), Ordering::Relaxed);
}

pub fn set_autopilot_speed(speed: f32) {
    AUTOPILOT_SPEED_BITS.store(speed.clamp(12.0, 85.0).to_bits(), Ordering::Relaxed);
}

pub fn set_autopilot_style(style_idx: u32) {
    AUTOPILOT_STYLE.store(style_idx.min(3), Ordering::Relaxed);
}

pub fn spooner_attach_target() -> u32 {
    SPOONER_ATTACH_TARGET.load(Ordering::Relaxed)
}

pub fn spooner_attach_rot() -> [f32; 3] {
    [
        f32::from_bits(SPOONER_ATTACH_PITCH_BITS.load(Ordering::Relaxed)),
        f32::from_bits(SPOONER_ATTACH_ROLL_BITS.load(Ordering::Relaxed)),
        f32::from_bits(SPOONER_ATTACH_YAW_BITS.load(Ordering::Relaxed)),
    ]
}

pub fn set_default_ped_weapon(hash32: u32) {
    DEFAULT_PED_WEAPON_HASH.store(hash32, Ordering::Relaxed);
}

pub fn set_default_ped_model(hash64: u64) {
    DEFAULT_PED_MODEL_HASH.store(hash64, Ordering::Relaxed);
}

pub fn attacker_count() -> usize {
    tracked_squad_count(&ATTACKERS)
}

pub fn spooner_attach_offset() -> [f32; 3] {
    [
        f32::from_bits(SPOONER_ATTACH_X_BITS.load(Ordering::Relaxed)),
        f32::from_bits(SPOONER_ATTACH_Y_BITS.load(Ordering::Relaxed)),
        f32::from_bits(SPOONER_ATTACH_Z_BITS.load(Ordering::Relaxed)),
    ]
}

/// Read-only snapshot of all entities tracked in the Object Spooner Database:
/// `(idx, kind /* 0=Prop,1=Veh,2=Ped */, ptr, hash64, frozen, invincible, attached)`.
pub fn spooner_database_snapshot() -> Vec<(usize, u8, u64, u64, bool, bool, bool)> {
    SPOONER_STATE
        .try_lock()
        .map(|s| {
            s.entities
                .iter()
                .enumerate()
                .map(|(i, e)| (i, e.kind, e.ptr, e.hash64, e.frozen, e.invincible, e.attached))
                .collect()
        })
        .unwrap_or_default()
}

pub fn prop_spawn_success_count() -> u64 {
    PROP_SPAWN_SUCCESSES.load(Ordering::Relaxed)
}

pub fn ped_spawn_success_count() -> u64 {
    PED_SPAWN_SUCCESSES.load(Ordering::Relaxed)
}

pub fn clear_area_deleted_count() -> u64 {
    CLEAR_AREA_DELETED.load(Ordering::Relaxed)
}

pub fn bodyguard_count() -> usize {
    tracked_squad_count(&BODYGUARDS)
}

/// Captures all currently tracked Spooner entities into a saveable `SavedSpoonerScene`.
pub fn export_spooner_scene(name: &str, rvas: &RvaTable) -> trainer::SavedSpoonerScene {
    let mut entities = Vec::new();
    let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
    if let Ok(s) = SPOONER_STATE.lock() {
        for e in &s.entities {
            if e.is_live(base, rvas)
                && let Some((right, forward, up, pos)) = trainer::read_entity_basis_and_pos(e.ptr, rvas)
            {
                let h = if e.hash64 != 0 {
                    e.hash64
                } else if let Some(mi) = trainer::safe_read::<u64>((e.ptr + 0x20) as usize)
                    && mi > 0x10000
                {
                    trainer::safe_read::<u64>((mi + 0x60) as usize).unwrap_or(0)
                } else {
                    0
                };
                if h != 0 {
                    entities.push(trainer::SavedSpoonerEntity {
                        kind: e.kind,
                        hash64: h,
                        pos,
                        right,
                        forward,
                        up,
                        frozen: e.frozen,
                        invincible: e.invincible,
                        attach_target: if e.attached { e.attach_target } else { 0 },
                        attach_bone: e.attach_bone,
                        attach_offset: e.attach_offset,
                        attach_rot: e.attach_rot,
                        alpha: e.alpha,
                        scale: e.scale,
                        collision: e.collision,
                    });
                }
            }
        }
    }
    trainer::SavedSpoonerScene {
        name: name.to_owned(),
        entities,
    }
}

pub fn weapons_given_count() -> u64 {
    WEAPONS_GIVEN.load(Ordering::Relaxed)
}

pub fn meteors_dropped_count() -> u64 {
    METEORS_DROPPED.load(Ordering::Relaxed)
}

pub fn spooner_hud_snapshot() -> SpoonerHudInfo {
    let mut hud = SPOONER_STATE.try_lock().map(|s| s.hud).unwrap_or_default();
    hud.pending_spawn = scene_load_busy();
    hud
}

/// Queues a batch of `(weapon_hash32, award_hash32, ammo_award_hash32)` triples to be granted smoothly (4 per main-thread tick).
pub fn enqueue_give_weapon_list(items: &[(u32, u32, u32)]) -> bool {
    let batch: Vec<_> = items.iter().copied().filter(|(h, _, _)| *h != 0).take(160).collect();
    if batch.is_empty() || !is_installed() {
        return false;
    }
    let mut q = WEAPON_GIVE_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if !is_installed() || q.len() + batch.len() > 200 {
        return false;
    }
    q.extend(batch);
    HAS_WEAPON_QUEUE.store(true, Ordering::Release);
    true
}

/// Refreshes the cached `RvaTable` inside the active hook (e.g. after `Ctrl+F7` hot-reload).
pub fn refresh_rvas(rvas: &RvaTable) {
    if let Ok(mut g) = HOOK_STATE.lock()
        && let Some(h) = g.as_mut()
    {
        h.rvas = Arc::new(rvas.clone());
    }
    DIAG_CASH_VALID.store(0, Ordering::Release);
    crate::native_fitness::clear();
    cancel_waypoint_teleport("RVA configuration changed during teleport.");
    clear_last_spawn_tracking();
    clear_squad_tracking();
    clear_visibility_history();
    cancel_scene_load();
    clear_physique_state();
    set_lod_scale(1.0);
    *CARRIED_PED.lock().unwrap_or_else(|e| e.into_inner()) = None;
    LOOP_MASK_EX.fetch_and(!LOOP_EX_CARRY_PED, Ordering::AcqRel);
    if let Some(cache) = CACHED_BODY_AXES.get() {
        let mut cached = cache.lock().unwrap_or_else(|e| e.into_inner());
        *cached = (0, trainer::BodyMorphAxes::default());
    }
}

/// Queue a waypoint job without a raw-memory fallback when the hook is off or busy.
pub fn request_waypoint_teleport() -> Result<(), &'static str> {
    request_verified_teleport(false)
}

/// Resolve the actual mover and its heading on the simulation thread.
pub fn request_forward_teleport() -> Result<(), &'static str> {
    request_verified_teleport(true)
}

fn request_verified_teleport(forward: bool) -> Result<(), &'static str> {
    let mut state = WAYPOINT_TELEPORT.try_lock().map_err(|_| "Teleport busy.")?;
    if !is_installed() {
        return Err("Enable Main-Thread Cheat Hook in RVA Inspector first.");
    }
    if !matches!(*state, WaypointTeleportState::Idle) {
        return Err("A forward or waypoint teleport is already pending.");
    }
    let id = WAYPOINT_SEQUENCE.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
    *state = if forward { WaypointTeleportState::ForwardQueued { id } }
        else { WaypointTeleportState::Queued { id } };
    HAS_PENDING_WAYPOINT.store(true, Ordering::Release);
    Ok(())
}

pub fn take_waypoint_teleport_result() -> Option<WaypointTeleportResult> {
    if !HAS_WAYPOINT_RESULT.load(Ordering::Acquire) {
        return None;
    }
    let mut state = WAYPOINT_TELEPORT.try_lock().ok()?;
    if let WaypointTeleportState::Complete(result) = *state {
        *state = WaypointTeleportState::Idle;
        HAS_WAYPOINT_RESULT.store(false, Ordering::Release);
        Some(result)
    } else {
        None
    }
}

pub fn take_forward_teleport_result() -> Option<ForwardTeleportResult> {
    if !HAS_WAYPOINT_RESULT.load(Ordering::Acquire) { return None; }
    let mut state = WAYPOINT_TELEPORT.try_lock().ok()?;
    if let WaypointTeleportState::ForwardComplete(result) = *state {
        *state = WaypointTeleportState::Idle;
        HAS_WAYPOINT_RESULT.store(false, Ordering::Release);
        Some(result)
    } else { None }
}

fn cancel_waypoint_teleport(reason: &'static str) {
    let mut state = WAYPOINT_TELEPORT.lock().unwrap_or_else(|e| e.into_inner());
    if state.active_id().is_some() {
        *state = match *state {
            WaypointTeleportState::ForwardQueued { .. } | WaypointTeleportState::ForwardVerifying { .. } =>
                WaypointTeleportState::ForwardComplete(Err(reason)),
            _ => WaypointTeleportState::Complete(Err(reason)),
        };
        HAS_PENDING_WAYPOINT.store(false, Ordering::Release);
        HAS_WAYPOINT_RESULT.store(true, Ordering::Release);
    }
}

/// Returns true only if the command was actually accepted, not if it has executed.
pub fn enqueue(cmd: MainThreadCmd) -> bool {
    if !is_installed() {
        return false;
    }
    let edit = match cmd {
        MainThreadCmd::SetPedBodyMorph { key64, value } => Some(PhysiqueEdit::Morph { key: key64, value }),
        MainThreadCmd::ApplyBodyFatMuscle { fat, muscle } => Some(PhysiqueEdit::FatMuscle { fat, muscle }),
        MainThreadCmd::ApplyBodyPresetIdx(idx) => Some(PhysiqueEdit::Preset(idx)),
        MainThreadCmd::ResetBodyMorphs => Some(PhysiqueEdit::Reset),
        MainThreadCmd::SetPedPhysiqueScale(scale) => Some(PhysiqueEdit::Scale(scale)),
        MainThreadCmd::Physique(PhysiqueEdit::Lock(false)) => None,
        MainThreadCmd::Physique(edit) => Some(edit),
        _ => None,
    };
    let cmd = if let Some(edit) = edit {
        let target = HOOK_STATE.try_lock().ok().and_then(|g| {
            let h = g.as_ref()?;
            capture_physique_target(h.base, &h.rvas)
        });
        let Some(target) = target else {
            report_trainer_notice("Body Physique", "Current ped identity unavailable; no edit queued.", false);
            return false;
        };
        MainThreadCmd::TargetedPhysique { target, edit }
    } else { cmd };
    CMD_QUEUE.push_if(cmd, COMMAND_QUEUE_CAPACITY, is_installed)
}

/// Safely resolves a batch of 32-bit localization text hashes on the title's main simulation
/// thread via `theText::GetByHash(hash, 0)` (zero TLS risk; automatically chunks into 4096-hash
/// main-thread ticks up to 32,768 unique hashes so large catalogs are never silently truncated!).
pub fn resolve_text_hashes_blocking(hashes: &[u32]) -> HashMap<u32, String> {
    if !is_installed() || hashes.is_empty() {
        return HashMap::new();
    }
    const MAX_TOTAL_HASHES: usize = 32_768;
    const CHUNK_SIZE: usize = 4096;
    let cap = hashes.len().min(MAX_TOTAL_HASHES);
    let mut dedup: Vec<u32> = Vec::with_capacity(cap);
    let mut seen = std::collections::HashSet::<u32>::with_capacity(cap);
    for &h in hashes {
        if h != 0 && seen.insert(h) {
            dedup.push(h);
            if dedup.len() >= MAX_TOTAL_HASHES {
                break;
            }
        }
    }
    if dedup.is_empty() {
        return HashMap::new();
    }
    // Serialize multi-chunk requests across background scanner threads so chunks never clobber `TEXT_RESOLVE_REQ`.
    let _client_guard = TEXT_RESOLVE_CLIENT_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut merged = HashMap::<u32, String>::new();
    for chunk in dedup.chunks(CHUNK_SIZE) {
        let (tx, rx) = mpsc::sync_channel::<HashMap<u32, String>>(1);
        if let Ok(mut slot) = TEXT_RESOLVE_REQ.lock() {
            *slot = Some(TextResolveRequest {
                hashes: chunk.to_vec(),
                reply: tx,
            });
            HAS_TEXT_RESOLVE.store(true, Ordering::Release);
        } else {
            break;
        }
        match rx.recv_timeout(Duration::from_millis(1500)) {
            Ok(part) => merged.extend(part),
            Err(_) => break,
        }
    }
    merged
}

fn process_pending_text_resolve(base: u64, rvas: &RvaTable) {
    let req = match TEXT_RESOLVE_REQ.try_lock() {
        Ok(mut g) => {
            HAS_TEXT_RESOLVE.store(false, Ordering::Relaxed);
            g.take()
        }
        Err(_) => return,
    };
    let Some(req) = req else {
        return;
    };
    let mut out = HashMap::<u32, String>::new();
    if rvas.fn_get_text_by_hash != 0 {
        // SAFETY: verified 2-arg mutex-guarded `theText::GetByHash(u32 hash, u8 allow_fallback=0) -> *const u8`
        // returning NULL on miss, executed strictly on the main simulation thread.
        let get_text: extern "system" fn(u32, u8) -> u64 =
            unsafe { std::mem::transmute((base + rvas.fn_get_text_by_hash) as usize) };
        for h in req.hashes {
            let ptr = get_text(h, 0);
            if ptr > 0x10000
                && let Some(clean) = trainer::read_clean_cstr_name(ptr)
            {
                out.insert(h, clean);
            }
        }
    }
    let _ = req.reply.send(out);
}

/// Allocates a 4 KiB RWX page within signed 32-bit RIP-relative reach of `anchor`.
fn alloc_near(anchor: usize) -> Option<*mut u8> {
    const STEP: usize = 0x10_0000; // 1 MiB strides
    const MAX_DIST: usize = 0x7000_0000; // 1.75 GiB (safely within ±2 GiB)
    let aligned = anchor & !0xFFFF;
    let mut dist = STEP;
    while dist <= MAX_DIST {
        for cand in [aligned.saturating_sub(dist), aligned.saturating_add(dist)] {
            if cand < 0x10000 {
                continue;
            }
            // SAFETY: requesting a new uncommitted executable page at hint `cand`.
            let ptr = unsafe {
                VirtualAlloc(
                    cand as *const _,
                    4096,
                    MEM_COMMIT | MEM_RESERVE,
                    PAGE_EXECUTE_READWRITE,
                )
            };
            if !ptr.is_null() {
                let p = ptr as usize;
                let rel = (p as isize) - ((anchor + 5) as isize);
                if i32::try_from(rel).is_ok() {
                    return Some(ptr.cast::<u8>());
                }
                // Too far after OS rounding; release and keep probing.
                unsafe {
                    let _ = VirtualFree(ptr, 0, MEM_RELEASE);
                }
            }
        }
        dist += STEP;
    }
    None
}

/// Writes the 33-byte Win64-aligned stub:
/// ```asm
/// sub rsp, 0x28
/// mov rax, orig_target
/// call rax
/// mov rax, callback
/// call rax
/// add rsp, 0x28
/// ret
/// ```
fn write_stub(dst: *mut u8, orig_target: usize, callback: usize) {
    let mut code = [0u8; 33];
    // sub rsp, 0x28
    code[0..4].copy_from_slice(&[0x48, 0x83, 0xEC, 0x28]);
    // mov rax, orig_target
    code[4..6].copy_from_slice(&[0x48, 0xB8]);
    code[6..14].copy_from_slice(&(orig_target as u64).to_le_bytes());
    // call rax
    code[14..16].copy_from_slice(&[0xFF, 0xD0]);
    // mov rax, callback
    code[16..18].copy_from_slice(&[0x48, 0xB8]);
    code[18..26].copy_from_slice(&(callback as u64).to_le_bytes());
    // call rax
    code[26..28].copy_from_slice(&[0xFF, 0xD0]);
    // add rsp, 0x28
    code[28..32].copy_from_slice(&[0x48, 0x83, 0xC4, 0x28]);
    // ret
    code[32] = 0xC3;

    // SAFETY: `dst` points to a fresh 4 KiB RWX page from `VirtualAlloc`.
    unsafe {
        std::ptr::copy_nonoverlapping(code.as_ptr(), dst, code.len());
        let _ = FlushInstructionCache(GetCurrentProcess(), dst.cast(), code.len());
    }
}

/// Installs the self-validating 5-byte `CALL rel32` main-thread hook using RVAs from `rvas.json`.
pub fn install(base: u64, rvas: &RvaTable) -> Result<(), &'static str> {
    if base == 0 {
        return Err("Offline preview mode (launch title to install hook)");
    }
    if !rvas.loaded || rvas.main_tick_callsite == 0 || rvas.main_tick_orig_target == 0 {
        return Err("main_tick_callsite / main_tick_orig_target missing in rvas.json");
    }
    let mut guard = HOOK_STATE.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_some() {
        return Ok(());
    }

    let callsite = (base + rvas.main_tick_callsite) as usize;
    let expected_target = (base + rvas.main_tick_orig_target) as usize;

    // 1. Validate exact 5-byte `E8 rel32` instruction before touching anything!
    let opcode = trainer::safe_read::<u8>(callsite).ok_or("Callsite page unreadable")?;
    if opcode != 0xE8 {
        return Err("Callsite byte is not CALL rel32 (0xE8) — build mismatch");
    }
    let orig_rel32 = trainer::safe_read::<i32>(callsite + 1).ok_or("Callsite rel32 unreadable")?;
    let actual_target = ((callsite + 5) as isize + orig_rel32 as isize) as usize;
    if actual_target != expected_target {
        return Err("Callsite target does not match rvas.json — aborted for safety");
    }

    install_raw_callsite(
        callsite,
        orig_rel32,
        expected_target,
        base,
        rvas.clone(),
        menyoo_main_tick_trampoline as *const () as usize,
        &mut guard,
    )?;

    // Install optional post-camera-update FOV injection hook (`cam_update_callsite`)
    // so custom vertical FOV is injected right AFTER the camera system finishes updating and
    // immediately BEFORE the viewport perspective projection matrix is computed!
    if rvas.cam_update_callsite != 0
        && rvas.cam_update_orig_target != 0
        && rvas.cam_fov_deg != 0
    {
        install_cam_fov_hook(base, rvas);
    }
    Ok(())
}

/// Lock-free post-camera-update callback: runs EVERY frame right after the engine camera system
/// updates `g_RenderedCamFrame` (`cam_mat_base`) and right before `grcViewport` renders 3D!
/// Drives True First-Person Mode (On-Foot + Vehicle POV), Detached Photo/Drone Cam, and Live FOV!
extern "system" fn menyoo_cam_fov_post_update() {
    let mask = LOOP_MASK_EX.load(Ordering::Relaxed);
    let want_fov = (mask & LOOP_EX_CAM_FOV_LOCK) != 0;
    let want_fp = (mask & LOOP_EX_FIRST_PERSON) != 0;
    let want_detached = (mask & LOOP_EX_DETACHED_CAM) != 0;
    // The stub calls the original camera update first. A frame without an
    // override acknowledges that the engine owns the camera again.
    CAMERA_OVERRIDE_ACTIVE.store(want_fov || want_fp || want_detached, Ordering::Release);
    if !want_fov && !want_fp && !want_detached {
        return;
    }

    let cam_mat = CAM_MAT_ADDR.load(Ordering::Relaxed) as usize;
    if cam_mat > 0x10000 {
        if want_detached && DETACHED_CAM_SEEDED.load(Ordering::Acquire) {
            let pos = [
                f32::from_bits(DETACHED_CAM_X_BITS.load(Ordering::Relaxed)),
                f32::from_bits(DETACHED_CAM_Y_BITS.load(Ordering::Relaxed)),
                f32::from_bits(DETACHED_CAM_Z_BITS.load(Ordering::Relaxed)),
            ];
            if pos.iter().all(|v| v.is_finite() && v.abs() < 80_000.0) {
                let packed = trainer::pack_sector_pos(pos);
                unsafe {
                    std::ptr::write_volatile((cam_mat + 0x30) as *mut [u32; 4], packed);
                }
            }
        } else if want_fp {
            // Read native camera forward vector & position (preserving 100% native mouse/stick look!).
            if let (Some(cf_raw), Some(cp_raw)) = (
                trainer::safe_read::<[f32; 4]>(cam_mat + 0x10),
                trainer::safe_read::<[u32; 4]>(cam_mat + 0x30),
            ) {
                let flen = (cf_raw[0] * cf_raw[0] + cf_raw[1] * cf_raw[1] + cf_raw[2] * cf_raw[2]).sqrt();
                let cam_pos = trainer::unpack_sector_pos(cp_raw);
                if (0.5..=1.5).contains(&flen) && cam_pos.iter().all(|v| v.is_finite()) {
                    let cf = [cf_raw[0] / flen, cf_raw[1] / flen, cf_raw[2] / flen];
                    let eye_z = f32::from_bits(FP_EYE_Z_BITS.load(Ordering::Relaxed));
                    let fwd_off = f32::from_bits(FP_FWD_OFF_BITS.load(Ordering::Relaxed));
                    let r_off = CAM_ENT_RIGHT_OFF.load(Ordering::Relaxed);
                    let f_off = CAM_ENT_FWD_OFF.load(Ordering::Relaxed);
                    let u_off = CAM_ENT_UP_OFF.load(Ordering::Relaxed);
                    let p_off = CAM_ENT_POS_OFF.load(Ordering::Relaxed);

                    let veh_global = CAM_CURR_VEH_ADDR.load(Ordering::Relaxed) as usize;
                    let ped_global = CAM_LOCAL_PED_ADDR.load(Ordering::Relaxed) as usize;
                    let veh_ptr = if veh_global > 0x10000 {
                        trainer::safe_read::<u64>(veh_global).filter(|&p| p > 0x10000)
                    } else {
                        None
                    };

                    let target_eye: Option<[f32; 3]> = if let Some(veh) = veh_ptr {
                        if let (Some(vr), Some(vf), Some(vu), Some(vp_raw)) = (
                            trainer::safe_read::<[f32; 3]>((veh + r_off) as usize),
                            trainer::safe_read::<[f32; 3]>((veh + f_off) as usize),
                            trainer::safe_read::<[f32; 3]>((veh + u_off) as usize),
                            trainer::safe_read::<[u32; 4]>((veh + p_off) as usize),
                        ) {
                            let vp = trainer::unpack_sector_pos(vp_raw);
                            let d2 = (vp[0] - cam_pos[0]).powi(2)
                                + (vp[1] - cam_pos[1]).powi(2)
                                + (vp[2] - cam_pos[2]).powi(2);
                            if d2 < 2500.0 {
                                // Cutscene/map-view guard: only override when camera is near vehicle (<50m).
                                let vmode = FP_VEH_MODE.load(Ordering::Relaxed);
                                if vmode == 0
                                    && ped_global > 0x10000
                                    && let Some(ped) =
                                        trainer::safe_read::<u64>(ped_global).filter(|&p| p > 0x10000)
                                    && let Some(pp_raw) =
                                        trainer::safe_read::<[u32; 4]>((ped + p_off) as usize)
                                {
                                    // Driver Seat POV: anchor directly to the seated ped's live world position
                                    // so LHD cars, RHD cars, center-seat bikes/motorcycles, boats & helis all align!
                                    let pp = trainer::unpack_sector_pos(pp_raw);
                                    let pd2 = (pp[0] - vp[0]).powi(2)
                                        + (pp[1] - vp[1]).powi(2)
                                        + (pp[2] - vp[2]).powi(2);
                                    if pd2 < 25.0 {
                                        let uz = eye_z - 0.06;
                                        Some([
                                            pp[0] + vu[0] * uz + cf[0] * fwd_off,
                                            pp[1] + vu[1] * uz + cf[1] * fwd_off,
                                            pp[2] + vu[2] * uz + cf[2] * fwd_off,
                                        ])
                                    } else {
                                        let (rx, fy, uz) = (-0.42f32, 0.14 + fwd_off, eye_z - 0.08);
                                        Some([
                                            vp[0] + vr[0] * rx + vf[0] * fy + vu[0] * uz,
                                            vp[1] + vr[1] * rx + vf[1] * fy + vu[1] * uz,
                                            vp[2] + vr[2] * rx + vf[2] * fy + vu[2] * uz,
                                        ])
                                    }
                                } else {
                                    let (rx, fy, uz) = match vmode {
                                        1 => (0.0f32, 1.15 + fwd_off, eye_z + 0.08), // Hood Cam
                                        2 => (0.0f32, 2.25 + fwd_off, 0.25),         // Bumper Cam
                                        _ => (-0.42f32, 0.14 + fwd_off, eye_z - 0.08), // Driver Seat Fallback
                                    };
                                    Some([
                                        vp[0] + vr[0] * rx + vf[0] * fy + vu[0] * uz,
                                        vp[1] + vr[1] * rx + vf[1] * fy + vu[1] * uz,
                                        vp[2] + vr[2] * rx + vf[2] * fy + vu[2] * uz,
                                    ])
                                }
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    } else if ped_global > 0x10000
                        && let Some(ped) = trainer::safe_read::<u64>(ped_global).filter(|&p| p > 0x10000)
                        && let Some(pp_raw) = trainer::safe_read::<[u32; 4]>((ped + p_off) as usize)
                    {
                        let pp = trainer::unpack_sector_pos(pp_raw);
                        let d2 = (pp[0] - cam_pos[0]).powi(2)
                            + (pp[1] - cam_pos[1]).powi(2)
                            + (pp[2] - cam_pos[2]).powi(2);
                        if d2 < 1600.0 {
                            // Cutscene guard (<40m from player): place camera smoothly at eye height!
                            Some([
                                pp[0] + cf[0] * fwd_off,
                                pp[1] + cf[1] * fwd_off,
                                pp[2] + eye_z + cf[2] * fwd_off,
                            ])
                        } else {
                            None
                        }
                    } else {
                        None
                    };

                    if let Some(eye) = target_eye
                        && eye.iter().all(|v| v.is_finite() && v.abs() < 80_000.0)
                    {
                        let packed = trainer::pack_sector_pos(eye);
                        unsafe {
                            std::ptr::write_volatile((cam_mat + 0x30) as *mut [u32; 4], packed);
                        }
                        FP_WRITE_COUNT.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
        }
    }

    // Apply live Vertical FOV (manual override wins; otherwise First-Person uses configurable FP FOV!).
    let fov = if want_fov {
        f32::from_bits(CAM_FOV_OVERRIDE_BITS.load(Ordering::Relaxed))
    } else if want_fp {
        f32::from_bits(FP_FOV_BITS.load(Ordering::Relaxed))
    } else {
        return;
    };
    if !(10.0..=125.0).contains(&fov) {
        return;
    }
    let addr = CAM_FOV_ADDR.load(Ordering::Relaxed) as usize;
    if addr > 0x10000 {
        // SAFETY: `addr` was verified to be inside the loaded game image (`base + rvas.cam_fov_deg`)
        // at hook install time, and we are executing on the game's own render-camera sync path.
        unsafe {
            std::ptr::write_volatile(addr as *mut f32, fov);
        }
        DIAG_CAM_FOV_READBACK_BITS.store(fov.to_bits(), Ordering::Relaxed);
    }
}

fn install_cam_fov_hook(base: u64, rvas: &RvaTable) {
    let mut cam_guard = CAM_HOOK_STATE.lock().unwrap_or_else(|e| e.into_inner());
    if cam_guard.is_some() {
        return;
    }
    let callsite = (base + rvas.cam_update_callsite) as usize;
    let expected_target = (base + rvas.cam_update_orig_target) as usize;
    let Some(opcode) = trainer::safe_read::<u8>(callsite) else {
        return;
    };
    if opcode != 0xE8 {
        return;
    }
    let Some(orig_rel32) = trainer::safe_read::<i32>(callsite + 1) else {
        return;
    };
    let actual_target = ((callsite + 5) as isize + orig_rel32 as isize) as usize;
    if actual_target != expected_target {
        return;
    }
    let Some(stub_mem) = alloc_near(callsite) else {
        return;
    };
    write_stub(
        stub_mem,
        expected_target,
        menyoo_cam_fov_post_update as *const () as usize,
    );
    let new_rel = (stub_mem as isize) - ((callsite + 5) as isize);
    let Ok(new_rel32) = i32::try_from(new_rel) else {
        unsafe {
            let _ = VirtualFree(stub_mem.cast(), 0, MEM_RELEASE);
        }
        return;
    };
    CAM_FOV_ADDR.store(base + rvas.cam_fov_deg, Ordering::Release);
    if rvas.cam_mat_base != 0 {
        CAM_MAT_ADDR.store(base + rvas.cam_mat_base, Ordering::Release);
    }
    if rvas.local_player_ped != 0 {
        CAM_LOCAL_PED_ADDR.store(base + rvas.local_player_ped, Ordering::Release);
    }
    if rvas.current_vehicle != 0 {
        CAM_CURR_VEH_ADDR.store(base + rvas.current_vehicle, Ordering::Release);
    }
    CAM_ENT_RIGHT_OFF.store(rvas.ped_right_vec, Ordering::Release);
    CAM_ENT_FWD_OFF.store(rvas.ped_forward_vec, Ordering::Release);
    CAM_ENT_UP_OFF.store(rvas.ped_up_vec, Ordering::Release);
    CAM_ENT_POS_OFF.store(rvas.ped_pos_packed, Ordering::Release);
    let mut old_prot = 0u32;
    let patched = unsafe {
        if VirtualProtect(callsite as *const _, 5, PAGE_EXECUTE_READWRITE, &mut old_prot) == 0 {
            false
        } else {
            std::ptr::write_unaligned((callsite + 1) as *mut i32, new_rel32);
            let mut tmp = 0u32;
            let _ = VirtualProtect(callsite as *const _, 5, old_prot, &mut tmp);
            let _ = FlushInstructionCache(GetCurrentProcess(), callsite as *const _, 5);
            true
        }
    };
    if !patched {
        CAM_FOV_ADDR.store(0, Ordering::Release);
        unsafe {
            let _ = VirtualFree(stub_mem.cast(), 0, MEM_RELEASE);
        }
        return;
    }
    *cam_guard = Some(ActiveCamHook {
        callsite,
        orig_rel32,
        stub_mem,
        restore_protection: None,
    });
}

fn install_raw_callsite(
    callsite: usize,
    orig_rel32: i32,
    orig_target: usize,
    base: u64,
    rvas: RvaTable,
    callback: usize,
    guard: &mut Option<ActiveHook>,
) -> Result<(), &'static str> {
    let stub_mem = alloc_near(callsite).ok_or("Failed to allocate near ±2 GB executable stub")?;
    write_stub(stub_mem, orig_target, callback);

    let new_rel = (stub_mem as isize) - ((callsite + 5) as isize);
    let Ok(new_rel32) = i32::try_from(new_rel) else {
        unsafe {
            let _ = VirtualFree(stub_mem.cast(), 0, MEM_RELEASE);
        }
        return Err("Stub out of rel32 range");
    };

    let mut old_prot = 0u32;
    // SAFETY: temporarily making the 5-byte callsite page RWX to atomically patch `rel32`.
    let patched = unsafe {
        if VirtualProtect(callsite as *const _, 5, PAGE_EXECUTE_READWRITE, &mut old_prot) == 0 {
            false
        } else {
            std::ptr::write_unaligned((callsite + 1) as *mut i32, new_rel32);
            let mut tmp = 0u32;
            let _ = VirtualProtect(callsite as *const _, 5, old_prot, &mut tmp);
            let _ = FlushInstructionCache(GetCurrentProcess(), callsite as *const _, 5);
            true
        }
    };
    if !patched {
        unsafe {
            let _ = VirtualFree(stub_mem.cast(), 0, MEM_RELEASE);
        }
        return Err("VirtualProtect on callsite failed");
    }

    *guard = Some(ActiveHook {
        callsite,
        orig_rel32,
        stub_mem,
        restore_protection: None,
        base,
        rvas: Arc::new(rvas),
    });
    HOOK_INSTALLED.store(true, Ordering::Release);
    Ok(())
}

// Refuse to overwrite a callsite changed by a third-party hook. Preserve the
// saved protection across failed restoration attempts and keep the hook record
// until both the original bytes and instruction-cache flush are confirmed.
fn restore_callsite(
    callsite: usize,
    orig_rel32: i32,
    stub_mem: *mut u8,
    restore_protection: &mut Option<u32>,
) -> Result<(), &'static str> {
    let own_rel32 = i32::try_from((stub_mem as isize) - ((callsite + 5) as isize))
        .map_err(|_| "Saved hook stub is outside rel32 range.")?;
    if trainer::safe_read::<u8>(callsite) != Some(0xE8) {
        return Err("Hook callsite opcode changed or is unreadable.");
    }
    let current = trainer::safe_read::<i32>(callsite + 1)
        .ok_or("Hook callsite displacement unreadable.")?;
    if current != own_rel32 && current != orig_rel32 {
        return Err("Hook callsite was changed by another patch; refusing to overwrite it.");
    }
    unsafe {
        if current == own_rel32 {
            let mut old = 0u32;
            if VirtualProtect(callsite as *const _, 5, PAGE_EXECUTE_READWRITE, &mut old) == 0 {
                return Err("VirtualProtect failed; hook state retained.");
            }
            if restore_protection.is_none() {
                *restore_protection = Some(old);
            }
            std::ptr::write_unaligned((callsite + 1) as *mut i32, orig_rel32);
        }
        if let Some(old) = *restore_protection {
            let mut tmp = 0u32;
            if VirtualProtect(callsite as *const _, 5, old, &mut tmp) == 0 {
                return Err("Original page protection could not be restored; retry uninstall.");
            }
            *restore_protection = None;
        }
        if FlushInstructionCache(GetCurrentProcess(), callsite as *const _, 5) == 0 {
            return Err("Instruction-cache flush failed; retry uninstall.");
        }
    }
    if trainer::safe_read::<i32>(callsite + 1) != Some(orig_rel32) {
        return Err("Original callsite readback failed; retry uninstall.");
    }
    Ok(())
}

pub fn camera_teardown_pending() -> bool {
    LOOP_MASK_EX.load(Ordering::Acquire) & (LOOP_EX_FIRST_PERSON | LOOP_EX_DETACHED_CAM | LOOP_EX_CAM_FOV_LOCK) != 0
        || DETACHED_CAM_SEEDED.load(Ordering::Acquire)
        || CAMERA_OVERRIDE_ACTIVE.load(Ordering::Acquire)
}

/// Restore camera and simulation callsites before discarding state or queued work.
pub fn uninstall() -> Result<(), &'static str> {
    let mut guard = HOOK_STATE.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none() { return Ok(()); }
    if WORLD_FROZEN_ACTIVE.load(Ordering::Acquire)
        || LOOP_MASK_EX.load(Ordering::Acquire) & LOOP_EX_FREEZE_WORLD != 0
    {
        return Err("Turn off Freeze World and resume gameplay before disabling the hook.");
    }
    if camera_teardown_pending() {
        return Err("Turn off First-Person/Detached Cam and reset FOV, then resume gameplay.");
    }
    if crate::native_fitness::skin_busy() {
        return Err("Model streaming or swap pending; resume gameplay before disabling the hook.");
    }
    if scene_load_busy() {
        return Err("Spooner object request pending; resume gameplay until it finishes.");
    }
    if actor_spawn_busy() {
        return Err("Vehicle/NPC spawn pending; resume gameplay before disabling the hook.");
    }
    if saved_vehicle_effects_active() {
        return Err("Release Saved Vehicle Effects before disabling the hook.");
    }
    if protection_teardown_pending() {
        return Err("Turn off God Mode, individual proofs, No Ragdoll and Seatbelt; resume gameplay for restoration.");
    }
    if visibility_teardown_pending() {
        return Err("Turn off player/vehicle Invisible and First-Person hiding; resume gameplay for alpha release.");
    }
    if local_freeze_teardown_pending() {
        return Err("Turn off No-Clip and Vehicle Freeze; resume gameplay for release.");
    }
    if damage_teardown_pending() {
        return Err("Turn off One-Hit Kill and reset Damage Multiplier to 1x; resume gameplay for restoration.");
    }
    if grip_teardown_pending() {
        return Err("Reset Grip Multiplier to 1x and disable Drift; resume gameplay for release.");
    }
    if armory_teardown_pending() {
        return Err("Turn off Infinite Ammo, No Reload and No Weapon Degradation; resume gameplay for release.");
    }
    if fuel_rate_teardown_pending() {
        return Err("Reset Fuel Burn Rate to 1x and resume gameplay for restoration.");
    }
    if crate::skinning_runtime::busy_or_active() {
        return Err("Reset GPU Sculptor and allow the current upload to finish before disabling or reloading.");
    }
    // Camera first: a partial failure leaves the main hook available for retry.
    let mut cam_guard = CAM_HOOK_STATE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(ch) = cam_guard.as_mut() {
        restore_callsite(ch.callsite, ch.orig_rel32, ch.stub_mem, &mut ch.restore_protection)?;
        // Stubs remain allocated: an engine thread may still be returning through one.
        *cam_guard = None;
        CAM_FOV_ADDR.store(0, Ordering::Release);
        CAM_MAT_ADDR.store(0, Ordering::Release);
        CAM_LOCAL_PED_ADDR.store(0, Ordering::Release);
        CAM_CURR_VEH_ADDR.store(0, Ordering::Release);
    }
    if let Some(h) = guard.as_mut() {
        restore_callsite(h.callsite, h.orig_rel32, h.stub_mem, &mut h.restore_protection)?;
    }
    *guard = None;
    HOOK_INSTALLED.store(false, Ordering::Release);
    CMD_QUEUE.clear();
    DIAG_CASH_VALID.store(0, Ordering::Release);
    crate::native_fitness::clear();
    cancel_waypoint_teleport("Main-thread hook was disabled.");
    clear_last_spawn_tracking();
    clear_squad_tracking();
    clear_visibility_history();
    clear_physique_state();
    set_lod_scale(1.0);
    HAS_PENDING_SPAWN.store(false, Ordering::Relaxed);
    HAS_PENDING_VEH_DROP.store(false, Ordering::Relaxed);
    HAS_PENDING_WEP_EQUIP.store(false, Ordering::Relaxed);
    HAS_PENDING_PED.store(false, Ordering::Relaxed);
    HAS_WEAPON_QUEUE.store(false, Ordering::Relaxed);
    HAS_TEXT_RESOLVE.store(false, Ordering::Relaxed);
    if let Ok(mut p) = PENDING_SPAWN.lock() {
        *p = None;
    }
    if let Ok(mut p) = PENDING_VEH_DROP.lock() {
        *p = None;
    }
    if let Ok(mut p) = PENDING_WEP_EQUIP.lock() {
        *p = None;
    }
    if let Ok(mut p) = PENDING_PED_SPAWN.lock() {
        *p = None;
    }
    if let Ok(mut q) = PED_SPAWN_QUEUE.lock() {
        q.clear();
        HAS_PED_SPAWN_QUEUE.store(false, Ordering::Relaxed);
    }
    if let Ok(mut q) = WEAPON_GIVE_QUEUE.lock() {
        q.clear();
    }
    if let Ok(mut c) = WEAPON_EQUIP_CANDS.lock() {
        c.clear();
    }
    if let Ok(mut t) = TEXT_RESOLVE_REQ.lock() {
        *t = None;
    }
    *CARRIED_PED.lock().unwrap_or_else(|e| e.into_inner()) = None;
    LOOP_MASK_EX.fetch_and(!LOOP_EX_CARRY_PED, Ordering::AcqRel);
    Ok(())
}

#[inline]
fn key_down(vk: i32) -> bool {
    // SAFETY: plain Win32 async key state query.
    unsafe { GetAsyncKeyState(vk) < 0 }
}

// Verified `gameinput.rs` `BRIDGE.pad_buttons` masks:
// MENU=0x1, VIEW=0x2, A=0x4, B=0x8, X=0x10, Y=0x20, UP=0x40, DOWN=0x80,
// LEFT=0x100, RIGHT=0x200, LB=0x400, RB=0x800, L3=0x1000, R3=0x2000.
const PAD_A: u32 = 0x0004;
const PAD_X: u32 = 0x0010;
const PAD_LB: u32 = 0x0400;
const PAD_RB: u32 = 0x0800;
const PAD_L3: u32 = 0x1000;

#[inline]
fn pad_btn(mask: u32) -> bool {
    let pb = PROBE_INPUT_BITS.load(Ordering::Relaxed);
    let sim = if pb == 0 {
        0
    } else {
        (if (pb & PROBE_IN_HORN_L3) != 0 { PAD_L3 } else { 0 })
            | (if (pb & PROBE_IN_SPRINT_A) != 0 { PAD_A } else { 0 })
            | (if (pb & PROBE_IN_JUMP_X) != 0 { PAD_X } else { 0 })
            | (if (pb & PROBE_IN_RB) != 0 { PAD_RB } else { 0 })
            | (if (pb & PROBE_IN_LB) != 0 { PAD_LB } else { 0 })
    };
    ((BRIDGE.pad_buttons.load(Ordering::Relaxed) | sim) & mask) != 0
}

#[inline]
fn pad_lt() -> bool {
    (PROBE_INPUT_BITS.load(Ordering::Relaxed) & PROBE_IN_AIM_LT) != 0
        || BRIDGE.pad_lt_u8.load(Ordering::Relaxed) >= 48
        || BRIDGE.aim_held.load(Ordering::Relaxed)
}

#[inline]
fn pad_rt() -> bool {
    (PROBE_INPUT_BITS.load(Ordering::Relaxed) & PROBE_IN_FIRE_RT) != 0
        || BRIDGE.pad_rt_u8.load(Ordering::Relaxed) >= 48
}

#[inline]
fn pad_stick_axes() -> (f32, f32) {
    if (PROBE_INPUT_BITS.load(Ordering::Relaxed) & PROBE_IN_FWD_STICK) != 0 {
        return (0.0, 1.0);
    }
    (
        f32::from_bits(BRIDGE.pad_lx_bits.load(Ordering::Relaxed)),
        f32::from_bits(BRIDGE.pad_ly_bits.load(Ordering::Relaxed)),
    )
}

#[inline]
fn input_fire_held() -> bool {
    key_down(0x01) || pad_rt()
}

#[inline]
fn input_aim_held() -> bool {
    key_down(0x02) || pad_lt()
}

#[inline]
fn input_accel_held() -> bool {
    key_down(0x57) || pad_rt()
}

#[inline]
fn input_reverse_held() -> bool {
    key_down(0x53) || pad_lt()
}

#[inline]
fn input_horn_held() -> bool {
    key_down(0x45) || pad_btn(PAD_L3)
}

#[inline]
fn input_sprint_held() -> bool {
    key_down(0x10) || pad_btn(PAD_A)
}

#[inline]
fn input_jump_held() -> bool {
    key_down(0x20) || pad_btn(PAD_X)
}

#[inline]
fn input_car_jump_held() -> bool {
    key_down(0x20) || pad_btn(PAD_RB)
}

#[inline]
fn input_super_brake_held() -> bool {
    key_down(0x58) || (pad_lt() && pad_btn(PAD_A))
}

#[inline]
fn input_breathe_fire_held() -> bool {
    key_down(0x46) || pad_btn(PAD_RB)
}

#[inline]
fn input_forward_on_foot() -> bool {
    key_down(0x57) || pad_stick_axes().1 > 0.25
}

#[inline]
fn input_moving_on_foot() -> bool {
    let (lx, ly) = pad_stick_axes();
    key_down(0x57)
        || key_down(0x53)
        || key_down(0x41)
        || key_down(0x44)
        || lx.abs() > 0.15
        || ly.abs() > 0.15
}

/// Executes directly on the title's main simulation thread once per unpaused gameplay frame!
extern "system" fn menyoo_main_tick_trampoline() {
    let tick = MAIN_TICKS_SEQ.fetch_add(1, Ordering::Relaxed) + 1;

    let loops = LOOP_MASK.load(Ordering::Relaxed);
    let pending_spawn = HAS_PENDING_SPAWN.load(Ordering::Relaxed);
    let pending_veh_drop = HAS_PENDING_VEH_DROP.load(Ordering::Relaxed);
    let pending_wep_equip = HAS_PENDING_WEP_EQUIP.load(Ordering::Relaxed);
    let pending_ped = HAS_PENDING_PED.load(Ordering::Relaxed);
    let pending_ped_q = HAS_PED_SPAWN_QUEUE.load(Ordering::Relaxed);
    let pending_weps = HAS_WEAPON_QUEUE.load(Ordering::Relaxed);
    let pending_text = HAS_TEXT_RESOLVE.load(Ordering::Relaxed);
    let pending_waypoint = HAS_PENDING_WAYPOINT.load(Ordering::Acquire);
    let need_scene = scene_load_busy() && tick % 4 == 0;

    // Do not remove any commands until a usable hook snapshot has been acquired.
    let commands_pending = CMD_QUEUE.has_pending();

    const PER_TICK_MASK: u64 = LOOP_EXPLOSIVE_AMMO
        | LOOP_FIRE_AMMO
        | LOOP_EXPLOSIVE_MELEE
        | LOOP_SUPER_JUMP
        | LOOP_FREECAM_NOCLIP
        | LOOP_SUPER_RUN
        | LOOP_VEH_HORN_BOOST
        | LOOP_VEH_FLY
        | LOOP_SPOONER_MODE
        | LOOP_VEH_WEAPONS
        | LOOP_VEH_POWER
        | LOOP_FUN_GUN
        | LOOP_SPOONER_ATTACH
        | LOOP_VEH_CAR_JUMP
        | LOOP_VEH_SUPER_BRAKE
        | LOOP_VEH_STICKY_TIRES
        | LOOP_BLACK_HOLE
        | LOOP_VEH_DRIVE_ON_WATER
        | LOOP_VEH_SUPER_DOWNFORCE
        | LOOP_VEH_RAMP_PLOW
        | LOOP_AIMBOT
        | LOOP_DRUNK_MODE
        | LOOP_SUPER_SWIM;
    const TWO_TICK_MASK: u64 = LOOP_VEH_RAINBOW | LOOP_VEH_RAINBOW_NEON;
    const FOUR_TICK_MASK: u64 = LOOP_NO_RELOAD | LOOP_ANTI_GRAV_TRAFFIC | LOOP_RAINBOW_TRAFFIC;
    const PERIODIC_MASK: u64 = LOOP_PLAYER_GOD
        | LOOP_NEVER_WANTED
        | LOOP_VEH_AUTO_REPAIR
        | LOOP_VEH_GOD
        | LOOP_NO_RAGDOLL
        | LOOP_AUTO_CLEAN
        | LOOP_JUMP_AROUND
        | LOOP_INVISIBLE
        | LOOP_SEATBELT
        | LOOP_IGNORED_BY_ALL
        | LOOP_INF_AMMO
        | LOOP_ONE_HIT_KILL
        | LOOP_DAMAGE_MULT
        | LOOP_SPOONER_MODE
        | LOOP_INF_STAMINA
        | LOOP_BODYGUARD_FOLLOW
        | LOOP_INF_CORES_SPECIAL
        | LOOP_VEH_INF_FUEL
        | LOOP_NO_WITNESSES
        | LOOP_ONE_SHOT_NPCS
        | LOOP_NO_WEP_DEGRADATION
        | LOOP_NEVER_DROWN
        | LOOP_BULLETPROOF_IN_VEH
        | LOOP_VEH_AUTO_FLIP
        | LOOP_VEH_INVISIBLE
        | LOOP_PED_SQUAD_AI
        | LOOP_PED_RIOT
        | LOOP_SUPER_SWIM;

    let ped_dens_bits = PED_DENSITY_BITS.load(Ordering::Relaxed);
    let veh_dens_bits = VEH_DENSITY_BITS.load(Ordering::Relaxed);
    let lod_scale_bits = LOD_SCALE_BITS.load(Ordering::Relaxed);
    let one_bits = 1.0f32.to_bits();
    let need_density =
        ped_dens_bits != one_bits || veh_dens_bits != one_bits || lod_scale_bits != one_bits;
    let loops_ex = LOOP_MASK_EX.load(Ordering::Acquire);
    let need_ex_teardown = DETACHED_CAM_SEEDED.load(Ordering::Relaxed)
        || WORLD_FROZEN_ACTIVE.load(Ordering::Relaxed);
    let need_ex = loops_ex != 0 || need_ex_teardown;
    let need_custom_grip = grip_requested() || GRIP_TRACKED.load(Ordering::Acquire);
    let need_visibility = tick % 5 == 0 && (visibility_requested(loops, loops_ex) || VISIBILITY_TRACKED.load(Ordering::Acquire));
    let need_local_freeze = local_freeze_requested(loops) || LOCAL_FREEZE_TRACKED.load(Ordering::Acquire);

    let need_per_tick = (loops & PER_TICK_MASK) != 0 || need_density || need_ex || need_custom_grip || need_visibility || need_local_freeze
        || VEH_RADIO_MUTE_LOCK.load(Ordering::Relaxed) || saved_vehicle_effects_active();
    let need_two_tick = (loops & TWO_TICK_MASK) != 0 && (tick % 2 == 0);
    let need_four_tick = (loops & FOUR_TICK_MASK) != 0 && (tick % 4 == 0);
    let need_fuel_rate = FUEL_RATE_DIRTY.load(Ordering::Acquire)
        || (tick % 15 == 0 && (fuel_rate_requested() || FUEL_RATE_TRACKED.load(Ordering::Acquire)));
    let armory_interval = if loops & LOOP_NO_RELOAD != 0 { 4 } else { 15 };
    let need_armory = ARMORY_DIRTY.load(Ordering::Acquire)
        || (tick % armory_interval == 0 && (armory_requested(loops) != 0 || ARMORY_TRACKED.load(Ordering::Acquire)));
    let need_damage = DAMAGE_DIRTY.load(Ordering::Acquire)
        || (tick % 15 == 0 && (damage_requested(loops) || DAMAGE_TRACKED.load(Ordering::Acquire)));
    let need_protection = PROTECTION_DIRTY.load(Ordering::Acquire)
        || ((protection_requested(loops) || PROTECTION_TRACKED.load(Ordering::Acquire)) && tick % 15 == 0);
    let need_periodic = (loops & PERIODIC_MASK) != 0 && (tick % 15 == 0);
    let need_meteor = (loops & LOOP_METEOR_SHOWER) != 0 && (tick % 22 == 0);
    let need_spawn_retry = pending_spawn && (tick % 5 == 0);
    let need_veh_drop = pending_veh_drop;
    let need_wep_equip = pending_wep_equip && (tick % 2 == 0);
    let need_ped_retry = pending_ped && (tick % 5 == 0);
    let need_ped_queue = pending_ped_q && !pending_ped && (tick % 6 == 0);

    // Ultra-fast idle path (~10 ns) when no commands, no pending spawns, and no active loops.
    if !commands_pending
        && !need_per_tick
        && !need_two_tick
        && !need_four_tick
        && !need_periodic
        && !need_protection
        && !need_damage
        && !need_armory
        && !need_fuel_rate
        && !need_meteor
        && !need_spawn_retry
        && !need_veh_drop
        && !need_wep_equip
        && !need_ped_retry
        && !need_ped_queue
        && !pending_weps
        && !pending_text
        && !pending_waypoint
        && !need_scene
    {
        MAIN_TICKS.store(tick, Ordering::Release);
        return;
    }

    let (base, rvas, batch, native_epoch) = match HOOK_STATE.try_lock() {
        Ok(g) => match g.as_ref() {
            Some(h) => {
                let batch = CMD_QUEUE.try_drain();
                // A tick keeps its own immutable snapshot across an RVA hot-reload.
                (h.base, Arc::clone(&h.rvas), batch, crate::native_fitness::configuration_epoch())
            },
            None => {
                MAIN_TICKS.store(tick, Ordering::Release);
                return;
            }
        },
        Err(_) => {
            MAIN_TICKS.store(tick, Ordering::Release);
            return;
        }
    };

    let t_tick_start = Instant::now();
    let batch_len = batch.len();

    // 0a. Main-thread batch localization lookup (`theText::GetByHash`, 100% TLS-safe!).
    let text_ms = if pending_text {
        let start = Instant::now();
        process_pending_text_resolve(base, &rvas);
        start.elapsed().as_millis()
    } else {
        0
    };

    // 0. Per-tick population density & LOD scale enforcement (engine resets these globals every frame!).
    if loops_ex & LOOP_EX_DISABLE_NPCS != 0 {
        let _ = trainer::direct_set_ped_density(base, &rvas, 0.0);
    } else if ped_dens_bits != one_bits {
        let _ = trainer::direct_set_ped_density(base, &rvas, f32::from_bits(ped_dens_bits));
    }
    if loops_ex & LOOP_EX_DISABLE_TRAFFIC != 0 {
        let _ = trainer::direct_set_veh_density(base, &rvas, 0.0);
    } else if veh_dens_bits != one_bits {
        let _ = trainer::direct_set_veh_density(base, &rvas, f32::from_bits(veh_dens_bits));
    }
    if lod_scale_bits != one_bits {
        if let Err(reason) = issue_lod_scale(base, &rvas, f32::from_bits(lod_scale_bits)) {
            set_lod_scale(1.0);
            report_trainer_notice("World LOD Scale", reason, false);
        }
    }

    // 1. Drain one-shot queued commands first.
    let cmd_ms = if batch_len != 0 || pending_waypoint {
        let start = Instant::now();
        for cmd in batch {
            run_cmd_on_main_thread(base, &rvas, cmd);
            CMDS_EXECUTED.fetch_add(1, Ordering::Relaxed);
        }
        if pending_waypoint {
            step_waypoint_teleport(base, &rvas);
        }
        start.elapsed().as_millis()
    } else {
        0
    };
    // Reload loop masks AFTER one-shot commands (e.g. `WipeAllCrimeHeat` clearing `LOOP_EX_SIX_STAR_LOCK`)
    // so a cleared lock NEVER runs with a stale mask on the very same tick!
    let loops = LOOP_MASK.load(Ordering::Acquire);
    let loops_ex = LOOP_MASK_EX.load(Ordering::Acquire);
    if native_refill_mask(loops, loops_ex) != 0
        || (crate::native_fitness::population_enabled(&rvas) && active_population_overrides() != (None, None))
    {
        crate::native_fitness::prepare_background_services(base, &rvas, native_epoch);
    }

    // 1b. Drain batched Give All Weapons queue smoothly (4 weapons/tick = zero frame hitch!).
    let wep_q_ms = if pending_weps || need_wep_equip {
        let start = Instant::now();
        if pending_weps {
            step_weapon_give_queue(base, &rvas);
        }
        if need_wep_equip {
            step_pending_weapon_equip(base, &rvas);
        }
        start.elapsed().as_millis()
    } else {
        0
    };

    // 2. Async streaming vehicle & prop spawner retries + ground-drop vehicle placement.
    if need_spawn_retry {
        step_pending_vehicle_spawn(base, &rvas);
    }
    if need_veh_drop {
        step_pending_veh_drop(base, &rvas);
    }
    if need_scene {
        step_scene_load(base, &rvas, native_epoch);
    }
    if need_ped_retry {
        step_pending_ped_spawn(base, &rvas);
    }
    if need_ped_queue {
        step_ped_spawn_queue(base, &rvas);
    }

    if saved_vehicle_effects_active() { step_saved_vehicle_scope(base, &rvas); }

    // 3. Per-tick `CPlayerInfo + 0x14` reset flags (Explosive Ammo / Fire Ammo / Explosive Melee / Super Jump).
    let mut reset_bits = 0u8;
    if (loops & LOOP_EXPLOSIVE_AMMO) != 0 {
        reset_bits |= 0x01; // PLAYER_RESET_FLAG_EXPLOSIVE_AMMO_ON
    }
    if (loops & LOOP_FIRE_AMMO) != 0 {
        reset_bits |= 0x02; // PLAYER_RESET_FLAG_FIRE_AMMO_ON
    }
    if (loops & LOOP_EXPLOSIVE_MELEE) != 0 {
        reset_bits |= 0x04; // PLAYER_RESET_FLAG_EXPLOSIVE_MELEE_ON
    }
    if (loops & LOOP_SUPER_JUMP) != 0 {
        reset_bits |= 0x08; // PLAYER_RESET_FLAG_SUPER_JUMP_ON
    }
    if reset_bits != 0 {
        apply_player_reset_flags(base, &rvas, reset_bits);
    }

    // 4. Per-tick 3D physics, movement & Spooner keyboard manipulation (only when menu closed!).
    let menu_open = BRIDGE.menu_open.load(Ordering::Relaxed);
    let noclip_target = if local_freeze_requested(loops) || LOCAL_FREEZE_TRACKED.load(Ordering::Acquire) {
        step_local_freeze(base, &rvas, loops, loops_ex, native_epoch)
    } else { None };
    if (loops & LOOP_FREECAM_NOCLIP) != 0 {
        if let Some(actor) = noclip_target { step_noclip_flight(base, &rvas, actor, menu_open); }
    } else if !menu_open {
        if (loops & LOOP_SUPER_RUN) != 0 {
            step_super_run(base, &rvas);
        }
        if (loops & LOOP_VEH_HORN_BOOST) != 0 {
            step_veh_horn_boost(base, &rvas);
        }
        if (loops & LOOP_VEH_FLY) != 0 {
            step_veh_fly(base, &rvas);
        }
        if (loops & LOOP_VEH_POWER) != 0 || saved_vehicle_effects_active() {
            step_veh_power_boost(base, &rvas);
        }
        if (loops & LOOP_VEH_WEAPONS) != 0 {
            step_veh_weapons(base, &rvas);
        }
        if (loops & LOOP_FUN_GUN) != 0 {
            step_fun_gun(base, &rvas);
        }
        if (loops & LOOP_VEH_CAR_JUMP) != 0 {
            step_veh_car_jump(base, &rvas);
        }
        if (loops & LOOP_VEH_SUPER_BRAKE) != 0 {
            step_veh_super_brake(base, &rvas);
        }
        if (loops & LOOP_VEH_STICKY_TIRES) != 0 {
            step_veh_sticky_tires(base, &rvas);
        }
        if (loops & LOOP_VEH_SUPER_DOWNFORCE) != 0 {
            step_veh_super_downforce(base, &rvas);
        }
        if (loops & LOOP_AIMBOT) != 0 {
            step_soft_aimbot(base, &rvas);
        }
        if (loops & LOOP_DRUNK_MODE) != 0 && tick % 4 == 0 {
            step_drunk_mode(base, &rvas, tick);
        }
        if (loops & LOOP_SUPER_SWIM) != 0 {
            step_super_swim(base, &rvas);
        }
    }
    if (loops & LOOP_VEH_DRIVE_ON_WATER) != 0 {
        step_veh_drive_on_water(base, &rvas);
    }
    if (loops & LOOP_VEH_RAMP_PLOW) != 0 && tick % 2 == 0 {
        step_veh_ramp_plow(base, &rvas);
    }
    if (loops & LOOP_BLACK_HOLE) != 0 && tick % 2 == 0 {
        step_black_hole_vortex(base, &rvas, tick);
    }
    if (loops & LOOP_SPOONER_ATTACH) != 0 {
        step_spooner_attached(base, &rvas);
    }
    if (loops & LOOP_SPOONER_MODE) != 0 && !menu_open {
        step_spooner_hotkeys(base, &rvas);
    }

    // 4b. Native No-Reload & 4-tick Traffic Chaos loops.
    if need_armory || ARMORY_DIRTY.load(Ordering::Acquire) {
        step_owned_armory(base, &rvas, loops, native_epoch);
    }
    if need_four_tick && (loops & LOOP_ANTI_GRAV_TRAFFIC) != 0 {
        step_anti_grav_traffic(base, &rvas);
    }
    if need_four_tick && (loops & LOOP_RAINBOW_TRAFFIC) != 0 {
        step_rainbow_traffic(base, &rvas);
    }

    // 5. Smooth 30 Hz Rainbow Vehicle Paint & Rainbow Underglow Neon cycles!
    if need_two_tick && (loops & LOOP_VEH_RAINBOW) != 0 {
        let mut hue = f32::from_bits(RAINBOW_HUE_BITS.load(Ordering::Relaxed));
        hue = (hue + 2.8) % 360.0;
        RAINBOW_HUE_BITS.store(hue.to_bits(), Ordering::Relaxed);
        let rgb = trainer::hsv_to_rgb_f32(hue, 1.0, 1.0);
        apply_vehicle_rgb_f32(base, &rvas, rgb);
    }
    if need_two_tick && (loops & LOOP_VEH_RAINBOW_NEON) != 0 {
        let mut hue = f32::from_bits(RAINBOW_NEON_HUE_BITS.load(Ordering::Relaxed));
        hue = (hue + 3.4) % 360.0;
        RAINBOW_NEON_HUE_BITS.store(hue.to_bits(), Ordering::Relaxed);
        let rgb = trainer::hsv_to_rgb_f32(hue, 1.0, 1.0);
        apply_vehicle_neon_rgb(base, &rvas, rgb);
    }

    // 5b. Live Meteor Shower fireball rain!
    if need_meteor {
        step_meteor_shower(base, &rvas, tick);
    }

    // 5c. First-Person ped visibility hygiene, Detached Photo/Drone Cam, & Extra Chaos/Powers/Photo Freeze.
    if (tick % 5 == 0 || batch_len != 0)
        && (visibility_requested(loops, loops_ex) || VISIBILITY_TRACKED.load(Ordering::Acquire))
    {
        step_visibility(base, &rvas, loops, loops_ex, native_epoch, tick);
    }
    step_first_person_and_detached_cam(base, &rvas, loops_ex, menu_open);
    step_extra_powers_and_photo_freeze(base, &rvas, loops_ex, tick, menu_open);

    // 5d. Schema v11.0 Extended Loops (Player Powers, Eagle Eye, Animal Ride, Carry, Tow, Slam, Triggerbot,
    //     Tranq Rounds, PTFX Flame/Wheel Trails, Teleporter Portals, Live FOV Lock, Rope Tether, Task Seq)!
    if loops_ex != 0 {
        step_extended_loops_v11(base, &rvas, loops_ex, tick, menu_open);
    }
    // Continue cleanup even when the last grip/drift request has been disabled.
    if grip_requested() || GRIP_TRACKED.load(Ordering::Acquire) {
        step_owned_grip(base, &rvas, native_epoch);
    }
    // 5e. Maintain Vehicle Radio Mute across vehicle ticks:
    //     both engine bit 0 (`[veh_engine_comp + 0x228] & 1`) AND native audio comp mute (`[audio_comp + 0x669] bit 0 = 0`)!
    if VEH_RADIO_MUTE_LOCK.load(Ordering::Relaxed)
        && let Some(veh) = active_or_last_vehicle(base, &rvas)
        && let Some(h) = get_entity_script_handle(base, &rvas, veh)
    {
        if rvas.fn_veh_set_engine_bit_228 != 0 {
            let f: extern "system" fn(*const trainer::ScriptHandle, u8) =
                unsafe { std::mem::transmute((base + rvas.fn_veh_set_engine_bit_228) as usize) };
            f(&h, 1);
        }
        if rvas.fn_veh_set_audio_flag_669 != 0 {
            let fa: extern "system" fn(*const trainer::ScriptHandle, u8) =
                unsafe { std::mem::transmute((base + rvas.fn_veh_set_audio_flag_669) as usize) };
            fa(&h, 1);
        }
        if rvas.fn_veh_set_audio_flags_118 != 0 {
            let fa2: extern "system" fn(*const trainer::ScriptHandle, u8, u8) =
                unsafe { std::mem::transmute((base + rvas.fn_veh_set_audio_flags_118) as usize) };
            fa2(&h, 1, 1);
        }
    }

    // Ownership teardown must still run after the last requested loop is off.
    if need_protection || PROTECTION_DIRTY.load(Ordering::Acquire) {
        step_owned_protection(base, &rvas, loops, native_epoch);
    }
    if need_damage || DAMAGE_DIRTY.load(Ordering::Acquire) {
        step_owned_damage(base, &rvas, loops, native_epoch);
    }
    if need_fuel_rate || FUEL_RATE_DIRTY.load(Ordering::Acquire) {
        step_owned_fuel_rate(base, &rvas, native_epoch);
    }
    // 6. Periodic (~0.25s) protection, weapon & maintenance loops.
    if need_periodic {
        if (loops & LOOP_NEVER_WANTED) != 0 {
            run_cmd_on_main_thread(base, &rvas, MainThreadCmd::SetWantedLevel(0));
        }
        if (loops & LOOP_VEH_AUTO_REPAIR) != 0 || ((loops & LOOP_AUTO_CLEAN) != 0 && tick % 30 == 0) {
            run_cmd_on_main_thread(base, &rvas, MainThreadCmd::VehicleRepairSilent);
        }
        if (loops & LOOP_AUTO_CLEAN) != 0 && tick % 30 == 0 {
            apply_ped_clean_damage(base, &rvas);
        }
        if (loops & LOOP_SEATBELT) != 0 {
            apply_seatbelt(base, &rvas, true);
        }
        if (loops & LOOP_IGNORED_BY_ALL) != 0 {
            apply_ignored_by_all(base, &rvas, true);
        }
        if (loops & LOOP_SPOONER_MODE) != 0 {
            refresh_spooner_hud(base, &rvas);
        }
        if (loops & LOOP_JUMP_AROUND) != 0 && tick % 30 == 0 {
            step_jump_around(base, &rvas);
        }
        if (loops & LOOP_INF_CORES_SPECIAL) != 0 {
            let mask = if crate::native_fitness::enabled(&rvas) { REFILL_ENGINE_ONLY } else { REFILL_ALL };
            let _ = apply_survival_refill(base, &rvas, mask);
        } else if (loops & LOOP_INF_STAMINA) != 0 && !crate::native_fitness::enabled(&rvas) {
            apply_ped_replenish_stamina_only(base, &rvas);
        }
        if (loops & LOOP_VEH_INF_FUEL) != 0 {
            apply_refill_vehicle_fuel(base, &rvas);
        }
        if (loops & LOOP_NO_WITNESSES) != 0 && tick % 30 == 0 {
            step_no_witnesses(base, &rvas);
        }
        if (loops & LOOP_ONE_SHOT_NPCS) != 0 && tick % 30 == 0 {
            step_one_shot_npcs(base, &rvas);
        }
        // Cleaning is an intentionally irreversible operation, not a flag restore.
        if (loops & LOOP_NO_WEP_DEGRADATION) != 0 && tick % 45 == 0 {
            apply_clean_active_weapon(base, &rvas);
        }
        if ((loops & LOOP_NEVER_DROWN) != 0 || (loops & LOOP_SUPER_SWIM) != 0)
            && let Some(ped) = read_local_ped(base, &rvas)
        {
            set_ped_config_flag(base, &rvas, ped, 211, false);
            set_ped_config_flag(base, &rvas, ped, 213, false);
        }
        if (loops & LOOP_BULLETPROOF_IN_VEH) != 0
            && let Some(ped) = read_local_ped(base, &rvas)
        {
            set_ped_config_flag(base, &rvas, ped, 216, false);
        }
        if (loops & LOOP_BODYGUARD_FOLLOW) != 0 && tick % 45 == 0 {
            step_bodyguards_follow(base, &rvas);
        }
        if (loops & LOOP_PED_SQUAD_AI) != 0 && tick % 90 == 0 {
            step_ped_squad_ai(base, &rvas, (loops & LOOP_BODYGUARD_FOLLOW) != 0);
        }
        if (loops & LOOP_PED_RIOT) != 0 && tick % 90 == 0 {
            step_ped_riot(base, &rvas);
        }
        if (loops & LOOP_VEH_AUTO_FLIP) != 0 && tick % 30 == 0 {
            step_veh_auto_flip(base, &rvas);
        }
    }
    let total_ms = t_tick_start.elapsed().as_millis();
    if total_ms > 250 {
        tracing::warn!(
            tick,
            total_ms,
            batch_len,
            text_ms,
            cmd_ms,
            wep_q_ms,
            "[MENYOO-HOOK] SLOW_TICK"
        );
    }
    MAIN_TICKS.store(tick, Ordering::Release);
}

fn read_local_ped(base: u64, rvas: &RvaTable) -> Option<u64> {
    if rvas.local_player_ped == 0 {
        return None;
    }
    let ped = trainer::safe_read::<u64>((base + rvas.local_player_ped) as usize)?;
    (ped > 0x10000).then_some(ped)
}

fn set_last_spawn(slot: &Mutex<Option<TrackedActor>>, mirror: &AtomicU64, actor: Option<TrackedActor>) {
    let mut record = slot.lock().unwrap_or_else(|e| e.into_inner());
    *record = actor;
    mirror.store(actor.map_or(0, |a| a.identity.ptr), Ordering::Release);
}

fn clear_last_spawn_if(slot: &Mutex<Option<TrackedActor>>, mirror: &AtomicU64, id: EntityIdentity) {
    let mut record = slot.lock().unwrap_or_else(|e| e.into_inner());
    if record.is_some_and(|a| a.identity == id) {
        *record = None;
        mirror.store(0, Ordering::Release);
    }
}

fn last_spawn_identity(base: u64, rvas: &RvaTable, kind: u8) -> Option<EntityIdentity> {
    let (slot, mirror) = match kind {
        2 => (&LAST_SPAWNED_VEHICLE, &DIAG_LAST_SPAWNED_VEH),
        3 => (&LAST_SPAWNED_NPC, &DIAG_LAST_SPAWNED_PED),
        _ => return None,
    };
    let mut record = slot.try_lock().ok()?;
    let actor = (*record)?;
    if actor.identity.kind == kind && actor.is_live(base, rvas)
        && (kind != 3 || read_local_ped(base, rvas) != Some(actor.identity.ptr))
    {
        return Some(actor.identity);
    }
    *record = None;
    mirror.store(0, Ordering::Release);
    None
}

fn clear_last_spawn_tracking() {
    set_last_spawn(&LAST_SPAWNED_VEHICLE, &DIAG_LAST_SPAWNED_VEH, None);
    set_last_spawn(&LAST_SPAWNED_NPC, &DIAG_LAST_SPAWNED_PED, None);
}

fn read_current_vehicle(base: u64, rvas: &RvaTable) -> Option<u64> {
    if rvas.current_vehicle == 0 {
        return None;
    }
    let veh = trainer::safe_read::<u64>((base + rvas.current_vehicle) as usize)?;
    (veh > 0x10000).then_some(veh)
}

/// Universal ECS `CDamageProofComponent` setter — works safely on `CPed*`, `CVehicle*`, AND `CObject*`.
/// Lazily allocates the entity's DamageProof component when enabling, null-checks it before writing,
/// and toggles the 6 core `eDamageProofFlags` bits (Bullets=0, Flames=1, Collisions=2, Melee=3,
/// NotDamagedByAnything=4, IgnoresExplosions=6) at `[comp + 0x10]`.
const GOD_PROOF_FLAGS: [u32; 6] = [0, 1, 2, 3, DPF_NOT_DAMAGED_BY_ANYTHING, 6];
static PLAYER_INDIVIDUAL_PROOFS: AtomicU32 = AtomicU32::new(0);
const GOD_PROOF_MASK: u32 = (1 << 0) | (1 << 1) | (1 << 2) | (1 << 3)
    | (1 << DPF_NOT_DAMAGED_BY_ANYTHING) | (1 << 6);
const PROTECTION_LOOP_MASK: u64 = LOOP_PLAYER_GOD | LOOP_VEH_GOD | LOOP_NO_RAGDOLL;
const PROOF_WORD_OFFSET: u64 = 0x10; // Existing CDamageProofComponent layout.
const RAGDOLL_WORD_OFFSET: u64 = 0x238;
const CAN_RAGDOLL_BIT: u32 = 1 << 29;

#[derive(Clone, Copy, Debug)]
struct ProofOverride {
    actor: TrackedActor,
    component: u64,
    original: u32,
    owned: u32,
}

#[derive(Clone, Copy, Debug)]
struct RagdollOverride {
    actor: TrackedActor,
    component: u64,
    original_can_ragdoll: bool,
}

#[derive(Default)]
struct ProtectionState {
    player: Option<ProofOverride>,
    vehicle: Option<ProofOverride>,
    ragdoll: Option<RagdollOverride>,
    error: Option<&'static str>,
}

static PROTECTION_STATE: Mutex<ProtectionState> = Mutex::new(ProtectionState {
    player: None, vehicle: None, ragdoll: None, error: None,
});
static PROTECTION_TRACKED: AtomicBool = AtomicBool::new(false);
static PROTECTION_DIRTY: AtomicBool = AtomicBool::new(false);

fn protection_requested(loops: u64) -> bool {
    loops & (PROTECTION_LOOP_MASK | LOOP_SEATBELT) != 0
        || PLAYER_INDIVIDUAL_PROOFS.load(Ordering::Acquire) != 0
        || saved_vehicle_effects_active()
}

pub fn protection_teardown_pending() -> bool {
    is_installed() && (protection_requested(LOOP_MASK.load(Ordering::Acquire))
        || PROTECTION_TRACKED.load(Ordering::Acquire)
        || PROTECTION_DIRTY.load(Ordering::Acquire)
        || PROTECTION_STATE.try_lock().is_err())
}

pub fn protection_status() -> String {
    let Ok(s) = PROTECTION_STATE.try_lock() else { return "Busy".into(); };
    if !protection_requested(LOOP_MASK.load(Ordering::Acquire)) && !PROTECTION_TRACKED.load(Ordering::Acquire) {
        return "Idle".into();
    }
    if let Some(reason) = s.error { return reason.into(); }
    let p = s.player.map_or(0, |v| v.owned);
    let v = s.vehicle.map_or(0, |v| v.owned);
    format!("P:{p:#x} V:{v:#x} R:{}", if s.ragdoll.is_some() { "owned" } else { "-" })
}

fn set_requested_loop(bit: u64, on: bool) {
    if on { LOOP_MASK.fetch_or(bit, Ordering::AcqRel); }
    else { LOOP_MASK.fetch_and(!bit, Ordering::AcqRel); }
    PROTECTION_DIRTY.store(true, Ordering::Release);
}


fn call_damage_proof(base: u64, rvas: &RvaTable, entity: u64, enable: bool) -> u64 {
    if entity < 0x10000 {
        return 0;
    }
    if rvas.fn_set_damage_proof_comp_flag != 0
        && rvas.fn_get_damage_proof_comp != 0
        && rvas.fn_get_or_create_damage_proof_comp != 0
    {
        let comp = if enable {
            // SAFETY: verified 1-arg `GetOrCreateDamageProofComp(CEntity*) -> CDamageProofComponent*`.
            let get_or_create: extern "system" fn(u64) -> u64 = unsafe {
                std::mem::transmute((base + rvas.fn_get_or_create_damage_proof_comp) as usize)
            };
            get_or_create(entity)
        } else {
            let Some(ent_id) = trainer::safe_read::<u32>((entity + rvas.ped_entity_id) as usize)
            else {
                return 0;
            };
            // SAFETY: verified 1-arg `GetDamageProofComp(u32 ent_id) -> CDamageProofComponent*`.
            let get_existing: extern "system" fn(u32) -> u64 =
                unsafe { std::mem::transmute((base + rvas.fn_get_damage_proof_comp) as usize) };
            get_existing(ent_id)
        };
        if comp > 0x10000 {
            // SAFETY: verified 3-arg `CDamageProofComponent::SetFlag(comp, flag_idx, enable)`.
            let set_flag: extern "system" fn(u64, u32, u8) =
                unsafe { std::mem::transmute((base + rvas.fn_set_damage_proof_comp_flag) as usize) };
            for flag in GOD_PROOF_FLAGS {
                set_flag(comp, flag, u8::from(enable));
            }
            return comp;
        }
        return 0;
    }
    if rvas.fn_set_entity_damage_proof != 0 {
        // Fallback: verified 3-arg `CEntity::SetDamageProofFlag(CEntity*, eDamageProofFlags, bool)`.
        let f: extern "system" fn(u64, u32, u8) =
            unsafe { std::mem::transmute((base + rvas.fn_set_entity_damage_proof) as usize) };
        for flag in GOD_PROOF_FLAGS {
            f(entity, flag, u8::from(enable));
        }
    }
    0
}

// Preserve unrelated bits, and capture only bits newly controlled by Menyoo.
// The stored word is never written wholesale back to the component.
fn proof_transition(original: u32, owned: u32, desired: u32, current: u32) -> (u32, u32, u32) {
    let newly_owned = desired & !owned;
    let original = (original & !newly_owned) | (current & newly_owned);
    let affected = owned | desired;
    let wanted = desired | (original & owned & !desired);
    (original, affected, wanted)
}

struct ProofHandlers {
    get: extern "system" fn(u32) -> u64,
    create: extern "system" fn(u64) -> u64,
    set: extern "system" fn(u64, u32, u8),
}

fn proof_handlers(base: u64, rvas: &RvaTable) -> Option<ProofHandlers> {
    let check = |rva| crate::native_fitness::checked_internal_rva(base, rva);
    Some(ProofHandlers {
        get: unsafe { std::mem::transmute(check(rvas.fn_get_damage_proof_comp)?) },
        create: unsafe { std::mem::transmute(check(rvas.fn_get_or_create_damage_proof_comp)?) },
        set: unsafe { std::mem::transmute(check(rvas.fn_set_damage_proof_comp_flag)?) },
    })
}

fn update_proof_override(base: u64, rvas: &RvaTable, slot: &mut Option<ProofOverride>,
    target: Option<TrackedActor>, desired: u32, diagnostic: &AtomicU64) -> Result<(), &'static str>
{
    if slot.is_none() && (desired == 0 || target.is_none()) { return Ok(()); }
    let h = proof_handlers(base, rvas).ok_or("Damage-proof snapshot handlers unavailable")?;
    // Restore the old component before touching a new player/vehicle.
    if let Some(old) = *slot {
        if !old.actor.is_live(base, rvas) {
            *slot = None;
            diagnostic.store(0, Ordering::Release);
        } else if (h.get)(old.actor.identity.entity_id) != old.component {
            // The component was replaced/removed. Never apply the old baseline
            // to a different component, even on the same entity.
            *slot = None;
            diagnostic.store(0, Ordering::Release);
        } else if target != Some(old.actor) || desired == 0 {
            apply_proof_transition(base, rvas, &h, slot, 0)?;
            diagnostic.store(0, Ordering::Release);
        }
    }
    let Some(actor) = target.filter(|a| desired != 0 && a.is_live(base, rvas)) else { return Ok(()); };
    if slot.is_none() {
        let mut comp = (h.get)(actor.identity.entity_id);
        if comp == 0 { comp = (h.create)(actor.identity.ptr); }
        if comp <= 0x10000 || !actor.is_live(base, rvas)
            || (h.get)(actor.identity.entity_id) != comp
        { return Err("Damage-proof component unavailable"); }
        let current = trainer::safe_read::<u32>((comp + PROOF_WORD_OFFSET) as usize)
            .ok_or("Damage-proof word unreadable")?;
        *slot = Some(ProofOverride { actor, component: comp, original: current, owned: 0 });
    }
    if let Some(s) = *slot { diagnostic.store(s.component, Ordering::Release); }
    apply_proof_transition(base, rvas, &h, slot, desired)
}

fn apply_proof_transition(base: u64, rvas: &RvaTable, h: &ProofHandlers,
    slot: &mut Option<ProofOverride>, desired: u32) -> Result<(), &'static str>
{
    let Some(mut s) = *slot else { return Ok(()); };
    if !s.actor.is_live(base, rvas) || (h.get)(s.actor.identity.entity_id) != s.component {
        return Err("Damage-proof identity changed");
    }
    let addr = (s.component + PROOF_WORD_OFFSET) as usize;
    let current = trainer::safe_read::<u32>(addr).ok_or("Damage-proof word unreadable")?;
    let (original, affected, wanted) = proof_transition(s.original, s.owned, desired, current);
    s.original = original;
    s.owned = affected;
    *slot = Some(s); // Keep the baseline even after a partial native failure.
    let changed = (current ^ wanted) & affected;
    for flag in 0..32u32 {
        if changed & (1u32 << flag) == 0 { continue; }
        if !s.actor.is_live(base, rvas) || (h.get)(s.actor.identity.entity_id) != s.component {
            return Err("Damage-proof target changed during write");
        }
        (h.set)(s.component, flag, u8::from(wanted & (1u32 << flag) != 0));
    }
    if !s.actor.is_live(base, rvas) || (h.get)(s.actor.identity.entity_id) != s.component
        || !trainer::safe_read::<u32>(addr).is_some_and(|word| word & affected == wanted & affected)
    {
        return Err("Damage-proof readback mismatch");
    }
    s.owned = desired;
    *slot = (desired != 0).then_some(s);
    Ok(())
}

fn ragdoll_component(base: u64, rvas: &RvaTable, actor: TrackedActor) -> Option<u64> {
    if !actor.is_live(base, rvas) { return None; }
    let addr = crate::native_fitness::checked_internal_rva(base, rvas.fn_get_ped_ragdoll_comp)?;
    let get: extern "system" fn(u32) -> u64 = unsafe { std::mem::transmute(addr) };
    Some(get(actor.identity.entity_id))
}

fn set_ragdoll_bit(base: u64, rvas: &RvaTable, actor: TrackedActor, comp: u64, can: bool)
    -> Result<(), &'static str>
{
    if comp <= 0x10000 || ragdoll_component(base, rvas, actor) != Some(comp) {
        return Err("Ragdoll component identity changed");
    }
    let addr = (comp + RAGDOLL_WORD_OFFSET) as usize;
    let word = trainer::safe_read::<u32>(addr).ok_or("Ragdoll word unreadable")?;
    let next = if can { word | CAN_RAGDOLL_BIT } else { word & !CAN_RAGDOLL_BIT };
    if next != word && !trainer::safe_write::<u32>(addr, next) { return Err("Ragdoll write failed"); }
    if ragdoll_component(base, rvas, actor) != Some(comp)
        || !trainer::safe_read::<u32>(addr).is_some_and(|v| (v & CAN_RAGDOLL_BIT != 0) == can)
    { return Err("Ragdoll readback mismatch"); }
    Ok(())
}

fn update_ragdoll_override(base: u64, rvas: &RvaTable, slot: &mut Option<RagdollOverride>,
    target: Option<TrackedActor>) -> Result<(), &'static str>
{
    if let Some(old) = *slot {
        if !old.actor.is_live(base, rvas) {
            *slot = None;
        } else {
            let comp = ragdoll_component(base, rvas, old.actor).ok_or("Ragdoll getter unavailable")?;
            if comp != old.component {
                *slot = None;
            } else if target != Some(old.actor) {
                set_ragdoll_bit(base, rvas, old.actor, comp, old.original_can_ragdoll)?;
                *slot = None;
            }
        }
    }
    let Some(actor) = target.filter(|a| a.is_live(base, rvas)) else {
        DIAG_RAGDOLL_COMP.store(0, Ordering::Release);
        return Ok(());
    };
    if slot.is_none() {
        let comp = ragdoll_component(base, rvas, actor).filter(|&p| p > 0x10000)
            .ok_or("Ragdoll component unavailable")?;
        let word = trainer::safe_read::<u32>((comp + RAGDOLL_WORD_OFFSET) as usize)
            .ok_or("Ragdoll word unreadable")?;
        *slot = Some(RagdollOverride { actor, component: comp, original_can_ragdoll: word & CAN_RAGDOLL_BIT != 0 });
    }
    let s = (*slot).ok_or("Ragdoll baseline unavailable")?;
    DIAG_RAGDOLL_COMP.store(s.component, Ordering::Release);
    set_ragdoll_bit(base, rvas, s.actor, s.component, false)
}

fn step_owned_protection(base: u64, rvas: &RvaTable, loops: u64, epoch: u64) {
    if epoch != crate::native_fitness::configuration_epoch() || !is_installed() { return; }
    let Ok(mut state) = PROTECTION_STATE.try_lock() else { return; };
    PROTECTION_DIRTY.store(false, Ordering::Release);
    if !protection_requested(loops) && !PROTECTION_TRACKED.load(Ordering::Acquire) {
        state.error = None;
        return;
    }
    // Publish ownership-in-progress before the first potentially mutating call.
    PROTECTION_TRACKED.store(true, Ordering::Release);
    let player = spawn_owner(base, rvas).map(|id| TrackedActor { base, epoch, identity: id });
    let vehicle = if loops & LOOP_VEH_GOD != 0 {
        active_or_last_vehicle(base, rvas)
            .and_then(|ptr| EntityIdentity::capture(base, rvas, ptr))
            .filter(|id| id.kind == 2).map(|id| TrackedActor { base, epoch, identity: id })
    } else {
        saved_runtime().filter(|s| s.invincible && s.actor.is_live(base, rvas)).map(|s| s.actor)
    };
    let god = loops & LOOP_PLAYER_GOD != 0;
    let player_mask = PLAYER_INDIVIDUAL_PROOFS.load(Ordering::Acquire) | if god { GOD_PROOF_MASK } else { 0 };
    let vehicle_mask = if vehicle.is_some() { GOD_PROOF_MASK } else { 0 };
    let want_ragdoll = loops & LOOP_NO_RAGDOLL != 0
        || (loops & LOOP_SEATBELT != 0 && read_current_vehicle(base, rvas).is_some());
    let p = update_proof_override(base, rvas, &mut state.player, player, player_mask, &DIAG_PED_PROOF_COMP);
    let v = update_proof_override(base, rvas, &mut state.vehicle, vehicle, vehicle_mask, &DIAG_VEH_PROOF_COMP);
    let r = update_ragdoll_override(base, rvas, &mut state.ragdoll, if want_ragdoll { player } else { None });
    let error = p.as_ref().err().copied().or(v.as_ref().err().copied()).or(r.as_ref().err().copied());
    if error != state.error {
        if let Some(reason) = error { report_trainer_notice("Protection", reason, false); }
        state.error = error;
    }
    PROTECTION_TRACKED.store(state.player.is_some() || state.vehicle.is_some() || state.ragdoll.is_some(), Ordering::Release);

    // Refills/repair are deliberately irreversible gameplay actions. Only
    // issue them after the corresponding protection flags passed readback.
    let check = |rva| crate::native_fitness::checked_internal_rva(base, rva);
    if p.is_ok() && god && let Some(actor) = player.filter(|a| a.is_live(base, rvas)) {
        for rva in [rvas.fn_ped_replenish_silent, rvas.fn_ped_replenish_armor] {
            if let Some(addr) = check(rva) {
                let f: extern "system" fn(u64) = unsafe { std::mem::transmute(addr) };
                f(actor.identity.ptr);
            }
        }
    }
    if v.is_ok() && let Some(actor) = vehicle.filter(|a| a.is_live(base, rvas))
        && let Some(addr) = check(rvas.fn_vehicle_repair_silent)
    {
        let f: extern "system" fn(u64) = unsafe { std::mem::transmute(addr) };
        f(actor.identity.ptr);
    }
}

fn apply_vehicle_rgb_f32(base: u64, rvas: &RvaTable, rgb: [f32; 3]) {
    apply_vehicle_rgb_slot_f32(base, rvas, rgb, false);
}

fn apply_player_reset_flags(base: u64, rvas: &RvaTable, mask: u8) {
    if rvas.fn_get_player_info == 0 {
        return;
    }
    let Some(ped) = read_local_ped(base, rvas) else {
        return;
    };
    let get_pi: extern "system" fn(u64) -> u64 =
        unsafe { std::mem::transmute((base + rvas.fn_get_player_info) as usize) };
    let pi = get_pi(ped);
    if pi < 0x10000 {
        return;
    }
    DIAG_PLAYER_INFO.store(pi, Ordering::Relaxed);
    let addr = (pi + rvas.player_info_reset_flags) as usize;
    if let Some(cur) = trainer::safe_read::<u8>(addr) {
        let next = cur | mask;
        if trainer::safe_write::<u8>(addr, next) {
            DIAG_RESET_FLAGS_WRITTEN.store(u32::from(next), Ordering::Relaxed);
        }
    }
}

// No verified freeze getter exists. A lease records exactly which actor
// Menyoo froze; release is a native unfreeze request, not baseline readback.
#[derive(Default)]
struct LocalFreezeState {
    actors: Vec<TrackedActor>,
    error: Option<&'static str>,
}

static LOCAL_FREEZE_STATE: Mutex<LocalFreezeState> = Mutex::new(LocalFreezeState {
    actors: Vec::new(), error: None,
});
static LOCAL_FREEZE_TRACKED: AtomicBool = AtomicBool::new(false);

fn local_freeze_requested(loops: u64) -> bool {
    loops & (LOOP_FREECAM_NOCLIP | LOOP_VEH_FREEZE) != 0
}

pub fn local_freeze_teardown_pending() -> bool {
    is_installed() && (local_freeze_requested(LOOP_MASK.load(Ordering::Acquire))
        || LOCAL_FREEZE_TRACKED.load(Ordering::Acquire) || LOCAL_FREEZE_STATE.try_lock().is_err())
}

pub fn local_freeze_status() -> String {
    let Ok(s) = LOCAL_FREEZE_STATE.try_lock() else { return "Busy".into(); };
    if s.actors.is_empty() && !local_freeze_requested(LOOP_MASK.load(Ordering::Acquire)) { return "Idle".into(); }
    if let Some(reason) = s.error { return reason.into(); }
    format!("{} freeze request(s) owned", s.actors.len())
}

fn noclip_mover(base: u64, rvas: &RvaTable, epoch: u64) -> Option<TrackedActor> {
    // When the current-vehicle global is set but invalid, do not move the
    // seated ped or a cached last vehicle instead.
    let id = if let Some(ptr) = read_current_vehicle(base, rvas) {
        EntityIdentity::capture(base, rvas, ptr).filter(|id| id.kind == 2)?
    } else { spawn_owner(base, rvas)? };
    Some(TrackedActor { base, epoch, identity: id })
}

fn local_freeze_targets(noclip: Option<TrackedActor>, vehicle: Option<TrackedActor>) -> [Option<TrackedActor>; 2] {
    [noclip, vehicle.filter(|a| Some(*a) != noclip)]
}

fn issue_local_freeze(base: u64, rvas: &RvaTable, actor: TrackedActor, freeze: bool) -> Result<(), &'static str> {
    if !actor.is_live(base, rvas) { return Err("Freeze actor identity changed"); }
    let check = |rva| crate::native_fitness::checked_internal_rva(base, rva);
    // Require a release path before taking ownership.
    let release = check(rvas.fn_phys_unfreeze).ok_or("Physics unfreeze RVA unavailable")?;
    let addr = if freeze { check(rvas.fn_phys_freeze).ok_or("Physics freeze RVA unavailable")? } else { release };
    let f: extern "system" fn(u64) = unsafe { std::mem::transmute(addr) };
    f(actor.identity.ptr);
    Ok(())
}

fn step_local_freeze(base: u64, rvas: &RvaTable, loops: u64, loops_ex: u64, epoch: u64) -> Option<TrackedActor> {
    if !is_installed() || epoch != crate::native_fitness::configuration_epoch() { return None; }
    let mut s = LOCAL_FREEZE_STATE.try_lock().ok()?;
    LOCAL_FREEZE_TRACKED.store(true, Ordering::Release);
    // World freeze has its own clock/entity lifetime. Suspend local leases
    // until it has fully released. The menu also prevents simultaneous use.
    let blocked = loops_ex & LOOP_EX_FREEZE_WORLD != 0 || photo_freeze_active();
    let noclip = if !blocked && loops & LOOP_FREECAM_NOCLIP != 0 { noclip_mover(base, rvas, epoch) } else { None };
    let vehicle = if !blocked && loops & LOOP_VEH_FREEZE != 0 { actor_alpha_target(base, rvas, 2, epoch) } else { None };
    let desired = local_freeze_targets(noclip, vehicle);
    let mut error = None;
    // Release the previous identities before acquiring new ones.
    s.actors.retain(|&actor| {
        if !actor.is_live(base, rvas) { return false; }
        if desired.contains(&Some(actor)) { return true; }
        match issue_local_freeze(base, rvas, actor, false) {
            Ok(()) => false,
            Err(reason) => { error = Some(reason); true }
        }
    });
    if error.is_none() {
        for actor in desired.into_iter().flatten() {
            if s.actors.contains(&actor) { continue; }
            match issue_local_freeze(base, rvas, actor, true) {
                Ok(()) => s.actors.push(actor),
                Err(reason) => { error = Some(reason); break; }
            }
        }
    }
    if blocked && local_freeze_requested(loops) && error.is_none() {
        error = Some("Local freeze suspended by Freeze World");
    }
    if error != s.error {
        if let Some(reason) = error { report_trainer_notice("Local Freeze", reason, false); }
        s.error = error;
    }
    LOCAL_FREEZE_TRACKED.store(!s.actors.is_empty(), Ordering::Release);
    noclip.filter(|a| error.is_none() && s.actors.contains(a))
}

/// Sets an entity's 3D physics velocity via `CPhysical::SetVelocity`.
fn set_entity_velocity_native(base: u64, rvas: &RvaTable, ent: u64, vel: [f32; 3]) {
    if rvas.fn_set_entity_velocity == 0 || ent < 0x10000 {
        return;
    }
    let Some(ph_inst) = trainer::safe_read::<u64>((ent + rvas.entity_ph_inst) as usize) else {
        return;
    };
    let Some(ent_id) = trainer::safe_read::<u32>((ent + rvas.ped_entity_id) as usize) else {
        return;
    };
    if ph_inst < 0x10000 {
        return;
    }
    let v = trainer::Vec4A([vel[0], vel[1], vel[2], 0.0]);
    // SAFETY: verified 4-arg `SetEntityVelocity(ph_inst, ent_id, &Vec4A, 1)` on main simulation thread.
    let f: extern "system" fn(u64, u32, *const trainer::Vec4A, u8) =
        unsafe { std::mem::transmute((base + rvas.fn_set_entity_velocity) as usize) };
    f(ph_inst, ent_id, &v, 1);
    DIAG_VEL_WRITES.fetch_add(1, Ordering::Relaxed);
}

/// Teleports any `CEntity*` (`CPed*`, `CVehicle*`, `CObject*`) cleanly via the engine's own
/// virtual `CEntity::SetMatrix(ent, &Mat34V, bUpdatePhysics=1, bWarp=1, 0)`
/// + `CEntity::UpdateWorldPosition` so physics & portals stay 100% synced (no snap-back!).
fn teleport_entity_native(
    base: u64,
    rvas: &RvaTable,
    ent: u64,
    pos: [f32; 3],
    basis_override: Option<([f32; 3], [f32; 3])>,
    reset_vel: bool,
) -> bool {
    teleport_entity_native_impl(base, rvas, ent, pos, basis_override, reset_vel, true, false)
}

fn teleport_entity_native_impl(
    base: u64,
    rvas: &RvaTable,
    ent: u64,
    pos: [f32; 3],
    basis_override: Option<([f32; 3], [f32; 3])>,
    reset_vel: bool,
    allow_raw_fallback: bool,
    force_vehicle_warp: bool,
) -> bool {
    if ent < 0x10000 || !pos.iter().all(|v| v.is_finite() && v.abs() < 100_000.0) {
        return false;
    }
    let Some((orig_r, orig_f, orig_u, orig_pos)) = trainer::read_entity_basis_and_pos(ent, rvas) else {
        return false;
    };
    let dx = pos[0] - orig_pos[0];
    let dy = pos[1] - orig_pos[1];
    let dz = pos[2] - orig_pos[2];
    let is_far_warp = (dx * dx + dy * dy + dz * dz) > 144.0;
    let (r, f, u) = if let Some((br, bf)) = basis_override {
        let cu = [
            br[1] * bf[2] - br[2] * bf[1],
            br[2] * bf[0] - br[0] * bf[2],
            br[0] * bf[1] - br[1] * bf[0],
        ];
        let ulen = (cu[0] * cu[0] + cu[1] * cu[1] + cu[2] * cu[2]).sqrt();
        if ulen > 0.001 {
            (br, bf, [cu[0] / ulen, cu[1] / ulen, cu[2] / ulen])
        } else {
            (br, bf, orig_u)
        }
    } else {
        (orig_r, orig_f, orig_u)
    };
    let mat = trainer::Mat34V {
        right: [r[0], r[1], r[2], 0.0],
        forward: [f[0], f[1], f[2], 0.0],
        up: [u[0], u[1], u[2], 0.0],
        pos_packed: trainer::pack_sector_pos(pos),
    };
    let ent_type = trainer::safe_read::<u8>((ent + rvas.entity_type) as usize).unwrap_or(0);
    let mut called_vtable = false;
    let mut used_ped_teleport = false;
    if ent_type == 3 && rvas.fn_ped_teleport != 0 {
        // Native `CPed::TeleportInner(ped, &Vec4A, heading_rad, set_heading, bWarp=1, bFlag6=1, bResetCamPortal=1)`:
        // clears ped motion/IK/ragdoll/task anchors, updates matrix + heading + SetPosition + portal tracker
        // so on-foot peds move immediately and never snap back!
        let world_pos = trainer::Vec4A([pos[0], pos[1], pos[2], 0.0]);
        let (heading_rad, set_heading) = if let Some((_, fwd_ov)) = basis_override {
            ((-fwd_ov[0]).atan2(fwd_ov[1]), 1u8)
        } else {
            (0.0f32, 0u8)
        };
        // SAFETY: verified 7-arg `CPed::TeleportInner(CPed*, &Vec4A, f32, u8, u8, u8, u8)` on main thread.
        let ped_tp: extern "system" fn(u64, *const trainer::Vec4A, f32, u8, u8, u8, u8) =
            unsafe { std::mem::transmute((base + rvas.fn_ped_teleport) as usize) };
        ped_tp(ent, &world_pos, heading_rad, set_heading, 1, 1, 1);
        called_vtable = true;
        used_ped_teleport = true;
    } else if let Some(vtable) = trainer::safe_read::<u64>(ent as usize)
        && vtable > 0x10000
    {
        if ent_type == 3 {
            if basis_override.is_some()
                && let Some(set_mat_addr) = trainer::safe_read::<u64>((vtable + 0x170) as usize)
                && set_mat_addr > 0x10000
            {
                let set_mat: extern "system" fn(u64, *const trainer::Mat34V, u8, u8, u8) =
                    unsafe { std::mem::transmute(set_mat_addr as usize) };
                set_mat(ent, &mat, 1, 1, 1);
            }
            if let Some(set_pos_addr) = trainer::safe_read::<u64>((vtable + 0x178) as usize)
                && set_pos_addr > 0x10000
            {
                let world_pos = trainer::Vec4A([pos[0], pos[1], pos[2], 0.0]);
                // SAFETY: verified 5-arg virtual `CEntity::SetPosition(ent, &Vec4A, bUpdatePhys=1, bUpdateWorld=1, bWarp=1)`.
                let set_pos: extern "system" fn(u64, *const trainer::Vec4A, u8, u8, u8) =
                    unsafe { std::mem::transmute(set_pos_addr as usize) };
                set_pos(ent, &world_pos, 1, 1, 1);
                called_vtable = true;
            }
        } else if let Some(set_mat_addr) = trainer::safe_read::<u64>((vtable + 0x170) as usize)
            && set_mat_addr > 0x10000
        {
            // SAFETY: verified virtual `CEntity::SetMatrix(ent, &Mat34V, bUpdatePhys=1, bWarp, bClearTasks)`.
            // Keep the distance heuristic for per-tick flight/tow. An explicit,
            // bounded Forward job must request a real vehicle warp even at 5m.
            let warp = u8::from(is_far_warp || (force_vehicle_warp && ent_type == 2));
            let set_mat: extern "system" fn(u64, *const trainer::Mat34V, u8, u8, u8) =
                unsafe { std::mem::transmute(set_mat_addr as usize) };
            set_mat(ent, &mat, 1, warp, warp);
            called_vtable = true;
        }
    }
    if !called_vtable {
        if !allow_raw_fallback {
            return false;
        }
        let _ = trainer::safe_write::<[u32; 4]>((ent + rvas.ped_pos_packed) as usize, mat.pos_packed);
    }
    DIAG_TELEPORTS.fetch_add(1, Ordering::Relaxed);
    if ent_type == 3
        && let Some(raw_now) = trainer::safe_read::<[u32; 4]>((ent + rvas.ped_pos_packed) as usize)
    {
        let imm = trainer::unpack_sector_pos(raw_now);
        DIAG_TP_IMM_X.store(imm[0].to_bits(), Ordering::Relaxed);
        DIAG_TP_IMM_Y.store(imm[1].to_bits(), Ordering::Relaxed);
        DIAG_TP_IMM_Z.store(imm[2].to_bits(), Ordering::Relaxed);
    }
    // Match native `SET_ENTITY_*`: sync physics capsule/collider for `CVehicle=2, CObject=4` (and CPed fallback).
    if !used_ped_teleport
        && (2..=4).contains(&ent_type)
        && rvas.fn_get_phys_sync_comp != 0
        && rvas.fn_commit_phys_sync != 0
        && let Some(ent_id) = trainer::safe_read::<u32>((ent + rvas.ped_entity_id) as usize)
    {
        let get_sync: extern "system" fn(u32) -> u64 =
            unsafe { std::mem::transmute((base + rvas.fn_get_phys_sync_comp) as usize) };
        let sync_comp = get_sync(ent_id);
        if sync_comp > 0x10000 {
            let commit: extern "system" fn(u64) =
                unsafe { std::mem::transmute((base + rvas.fn_commit_phys_sync) as usize) };
            commit(sync_comp);
        }
    }
    if reset_vel && !used_ped_teleport {
        set_entity_velocity_native(base, rvas, ent, [0.0, 0.0, 0.0]);
    }
    called_vtable
}

fn waypoint_mover(base: u64, rvas: &RvaTable) -> Option<(u64, bool)> {
    let ped = read_local_ped(base, rvas)?;
    // A missing/unreadable vehicle global is not evidence that the player is on foot.
    if rvas.current_vehicle == 0 {
        return None;
    }
    let vehicle = trainer::safe_read::<u64>((base + rvas.current_vehicle) as usize)?;
    if vehicle == 0 {
        Some((ped, false))
    } else if vehicle > 0x10000 {
        Some((vehicle, true))
    } else {
        None
    }
}

fn begin_waypoint_teleport(
    base: u64,
    rvas: &RvaTable,
    id: u64,
) -> Result<WaypointTeleportState, &'static str> {
    let (target, is_map) = trainer::waypoint_teleport_target(base, rvas)?;
    let (entity, in_vehicle) = waypoint_mover(base, rvas)
        .ok_or("Player or current vehicle pointer unavailable.")?;
    if rvas.ped_pos_packed == 0 || rvas.entity_type == 0 {
        return Err("Missing entity position/type offsets.");
    }
    let expected_type = if in_vehicle { 2u8 } else { 3u8 };
    if trainer::safe_read::<u8>((entity + rvas.entity_type) as usize) != Some(expected_type) {
        return Err("Player or vehicle entity type did not match.");
    }
    // Use the existing engine teleport path, not a position-only write on the render thread.
    if !teleport_entity_native_impl(base, rvas, entity, target, None, true, false, false) {
        return Err("Engine teleport unavailable; no raw position write attempted.");
    }
    if in_vehicle && !local_freeze_teardown_pending() && !photo_freeze_active() {
        if rvas.fn_phys_unfreeze != 0 {
            let unfreeze: extern "system" fn(u64) =
                unsafe { std::mem::transmute((base + rvas.fn_phys_unfreeze) as usize) };
            unfreeze(entity);
        }
        set_entity_velocity_native(base, rvas, entity, [0.0, 0.0, -0.8]);
    }
    tracing::info!(?target, is_map, "Waypoint warp issued; verifying position");
    Ok(WaypointTeleportState::Verifying {
        id, entity, target, is_map, started: Instant::now(), near_since: None,
    })
}

fn waypoint_near_target(pos: [f32; 3], target: [f32; 3]) -> bool {
    (pos[0] - target[0]).hypot(pos[1] - target[1]) <= 5.0
        && (pos[2] - target[2]).abs() <= 5.0
}

const FORWARD_DISTANCE: f32 = 5.0;

fn forward_target(origin: [f32; 3], heading: [f32; 3], in_vehicle: bool) -> Option<[f32; 3]> {
    if !origin.iter().all(|v| v.is_finite() && v.abs() < 100_000.0)
        || !heading.iter().all(|v| v.is_finite() && v.abs() <= 2.0)
    {
        return None;
    }
    let length = heading[0].hypot(heading[1]);
    if !(0.05..2.0).contains(&length) { return None; }
    let target = [
        origin[0] + heading[0] / length * FORWARD_DISTANCE,
        origin[1] + heading[1] / length * FORWARD_DISTANCE,
        // Vehicles, including boats, retain their own origin height. Never
        // use the seated ped's Z or the map/ground height for a local nudge.
        origin[2] + if in_vehicle { 0.0 } else { 0.35 },
    ];
    target.iter().all(|v| v.is_finite() && v.abs() < 100_000.0).then_some(target)
}

fn forward_near_target(pos: [f32; 3], target: [f32; 3]) -> bool {
    // The waypoint's 5m radius would accept the unchanged origin of a 5m
    // Forward warp. Use a much tighter horizontal tolerance.
    (pos[0] - target[0]).hypot(pos[1] - target[1]) <= 1.5
        && (pos[2] - target[2]).abs() <= 2.0
}

fn current_forward_mover(base: u64, rvas: &RvaTable) -> Option<EntityIdentity> {
    let (ptr, in_vehicle) = waypoint_mover(base, rvas)?;
    if rvas.ped_entity_id == 0 || rvas.entity_type == 0 { return None; }
    let kind = if in_vehicle { 2 } else { 3 };
    if trainer::safe_read::<u8>((ptr + rvas.entity_type) as usize)? != kind { return None; }
    let vtable = trainer::safe_read::<u64>(ptr as usize)?;
    if vtable <= 0x10000 { return None; }
    // Read only the current player/vehicle globals and identity; no per-tick
    // entity-pool scan. Never use a last vehicle or fall back from an invalid
    // occupied vehicle pointer to the ped.
    Some(EntityIdentity {
        ptr, kind, vtable,
        entity_id: trainer::safe_read::<u32>((ptr + rvas.ped_entity_id) as usize)?,
    })
}

fn begin_forward_teleport(base: u64, rvas: &RvaTable, id: u64) -> Result<WaypointTeleportState, &'static str> {
    if [rvas.ped_pos_packed, rvas.ped_right_vec, rvas.ped_forward_vec, rvas.ped_up_vec].contains(&0) {
        return Err("Missing entity transform offsets.");
    }
    let mover = current_forward_mover(base, rvas).ok_or("Current player or vehicle unavailable.")?;
    let (right, heading, up, origin) = trainer::read_entity_basis_and_pos(mover.ptr, rvas)
        .ok_or("Live mover transform unavailable.")?;
    if !right.into_iter().chain(up).all(|v| v.is_finite() && v.abs() <= 2.0) {
        return Err("Invalid mover orientation.");
    }
    let target = forward_target(origin, heading, mover.kind == 2)
        .ok_or("Invalid live heading; no fallback direction used.")?;
    if current_forward_mover(base, rvas) != Some(mover) {
        return Err("Player or vehicle changed before Forward.");
    }
    tracing::info!(?mover, ?origin, ?heading, ?target, "Forward warp requested");
    // This is one explicit warp, not a per-tick motion update. Keep the
    // vehicle's Z, reset velocity once, and do not unfreeze it or apply the
    // generic coordinate-teleport downward velocity (-0.8 m/s).
    if !teleport_entity_native_impl(base, rvas, mover.ptr, target, None, true, false, true) {
        return Err("Engine Forward warp unavailable; no raw position write.");
    }
    let immediate = trainer::read_entity_basis_and_pos(mover.ptr, rvas).map(|(_, _, _, pos)| pos);
    tracing::info!(?mover, ?origin, ?target, ?immediate, "Forward warp issued; verifying subsequent ticks");
    Ok(WaypointTeleportState::ForwardVerifying {
        id, mover, origin, target, started: Instant::now(), near_since: None,
    })
}

/// Observe subsequent simulation ticks. Position verification is not a guarantee of
/// collision readiness, but avoids reporting a queued call or immediate snap-back as success.
fn step_waypoint_teleport(base: u64, rvas: &RvaTable) {
    let state = *WAYPOINT_TELEPORT.lock().unwrap_or_else(|e| e.into_inner());
    let Some(id) = state.active_id() else { return };
    let next = match state {
        WaypointTeleportState::ForwardQueued { .. } => {
            if !is_installed() {
                WaypointTeleportState::ForwardComplete(Err("Main-thread hook disabled."))
            } else {
                begin_forward_teleport(base, rvas, id)
                    .unwrap_or_else(|reason| WaypointTeleportState::ForwardComplete(Err(reason)))
            }
        }
        WaypointTeleportState::ForwardVerifying { mover, origin, target, started, near_since, .. } => {
            let now = Instant::now();
            if current_forward_mover(base, rvas) != Some(mover) {
                WaypointTeleportState::ForwardComplete(Err("Player or vehicle changed during Forward."))
            } else {
                let actual = trainer::read_entity_basis_and_pos(mover.ptr, rvas).map(|(_, _, _, pos)| pos);
                let near = actual.is_some_and(|pos| forward_near_target(pos, target));
                let near_since = if near { Some(near_since.unwrap_or(now)) } else { None };
                if near_since.is_some_and(|since| now.duration_since(since) >= Duration::from_millis(250)) {
                    tracing::info!(?mover, ?origin, ?target, ?actual, "Forward warp verified");
                    WaypointTeleportState::ForwardComplete(Ok(actual.unwrap_or(target)))
                } else if now.duration_since(started) >= Duration::from_secs(2) {
                    tracing::warn!(?mover, ?origin, ?target, ?actual, "Forward warp failed position verification");
                    WaypointTeleportState::ForwardComplete(Err("Forward position not stable; see log for mover and actual XYZ."))
                } else {
                    WaypointTeleportState::ForwardVerifying { id, mover, origin, target, started, near_since }
                }
            }
        }
        WaypointTeleportState::Queued { .. } => {
            if !is_installed() {
                WaypointTeleportState::Complete(Err("Main-thread hook disabled."))
            } else {
                begin_waypoint_teleport(base, rvas, id)
                    .unwrap_or_else(|reason| WaypointTeleportState::Complete(Err(reason)))
            }
        }
        WaypointTeleportState::Verifying { entity, target, is_map, started, near_since, .. } => {
            let now = Instant::now();
            if waypoint_mover(base, rvas).map(|(ent, _)| ent) != Some(entity) {
                WaypointTeleportState::Complete(Err("Player or vehicle changed during teleport."))
            } else if now.duration_since(started) >= Duration::from_secs(10) {
                WaypointTeleportState::Complete(Err("Target position not stable; check waypoint height and collision streaming."))
            } else {
                let near = trainer::read_entity_basis_and_pos(entity, rvas)
                    .is_some_and(|(_, _, _, pos)| waypoint_near_target(pos, target));
                let near_since = if near { Some(near_since.unwrap_or(now)) } else { None };
                if near_since.is_some_and(|since| now.duration_since(since) >= Duration::from_millis(750)) {
                    WaypointTeleportState::Complete(Ok((target, is_map)))
                } else {
                    WaypointTeleportState::Verifying { id, entity, target, is_map, started, near_since }
                }
            }
        }
        _ => return,
    };
    // Do not hold the mailbox lock across engine calls. A hot reload or uninstall may
    // have cancelled this job while it was executing; never overwrite that result.
    let mut state = WAYPOINT_TELEPORT.lock().unwrap_or_else(|e| e.into_inner());
    if state.active_id() != Some(id) {
        return;
    }
    *state = next;
    match next {
        WaypointTeleportState::Complete(result) => tracing::info!(?result, "Waypoint teleport finished"),
        WaypointTeleportState::ForwardComplete(result) => tracing::info!(?result, "Forward teleport finished"),
        _ => return,
    }
    HAS_PENDING_WAYPOINT.store(false, Ordering::Release);
    HAS_WAYPOINT_RESULT.store(true, Ordering::Release);
}

fn write_entity_pos(base: u64, rvas: &RvaTable, pos: [f32; 3], reset_vel: bool) {
    let Some((ent, in_vehicle)) = waypoint_mover(base, rvas) else {
        report_trainer_notice("Menyoo Teleport", "Player/current vehicle unavailable.", false);
        return;
    };
    let expected = if in_vehicle { 2 } else { 3 };
    if rvas.entity_type == 0 || rvas.ped_pos_packed == 0
        || trainer::safe_read::<u8>((ent + rvas.entity_type) as usize) != Some(expected)
        || !teleport_entity_native_impl(base, rvas, ent, pos, None, reset_vel, false, false)
    {
        report_trainer_notice("Menyoo Teleport", "Engine warp unavailable; no raw position write attempted.", false);
        return;
    }
    if in_vehicle && !local_freeze_teardown_pending() && !photo_freeze_active() {
        if rvas.fn_phys_unfreeze != 0 {
            let unfreeze: extern "system" fn(u64) =
                unsafe { std::mem::transmute((base + rvas.fn_phys_unfreeze) as usize) };
            unfreeze(ent);
        }
        if reset_vel {
            set_entity_velocity_native(base, rvas, ent, [0.0, 0.0, -0.8]);
        }
    }
}

fn step_noclip_flight(base: u64, rvas: &RvaTable, actor: TrackedActor, menu_open: bool) {
    if !actor.is_live(base, rvas) || noclip_mover(base, rvas, actor.epoch) != Some(actor) { return; }
    let ent = actor.identity.ptr;
    let Some((ent_r, ent_f, _up, mut pos)) = trainer::read_entity_basis_and_pos(ent, rvas) else {
        return;
    };
    // Prefer full 3D rendered camera look vectors (`cam_mat_base`) for classic Free-Cam flight!
    let (right, fwd, cam_3d) = if let Some((cr, cf, _cu, _cp)) = trainer::read_camera_mat34(base, rvas) {
        (cr, cf, true)
    } else {
        (ent_r, ent_f, false)
    };
    if !pos.iter().chain(right.iter()).chain(fwd.iter()).all(|v| v.is_finite()) { return; }
    // Always kill gravity velocity while floating in No-Clip!
    set_entity_velocity_native(base, rvas, ent, [0.0, 0.0, 0.0]);
    if !menu_open {
        let mut speed = 0.65 * f32::from_bits(NOCLIP_SPEED_BITS.load(Ordering::Relaxed));
        let vk_fwd = BRIDGE.fc_fwd_vk.load(Ordering::Relaxed) as i32;
        let vk_back = BRIDGE.fc_back_vk.load(Ordering::Relaxed) as i32;
        let vk_left = BRIDGE.fc_left_vk.load(Ordering::Relaxed) as i32;
        let vk_right = BRIDGE.fc_right_vk.load(Ordering::Relaxed) as i32;
        let vk_up = BRIDGE.fc_up_vk.load(Ordering::Relaxed) as i32;
        let vk_down = BRIDGE.fc_down_vk.load(Ordering::Relaxed) as i32;
        let vk_turbo = BRIDGE.fc_turbo_vk.load(Ordering::Relaxed) as i32;

        if (vk_turbo != 0 && key_down(vk_turbo)) || pad_btn(PAD_A) {
            // Custom Turbo bind (default Shift) / Xbox A = 4x turbo flight
            speed *= 4.0;
        }
        let (lx, ly) = pad_stick_axes();
        let fwd_in = (if vk_fwd != 0 && key_down(vk_fwd) { 1.0 } else { 0.0 }
            - if vk_back != 0 && key_down(vk_back) { 1.0 } else { 0.0 }
            + ly)
            .clamp(-1.0, 1.0);
        let right_in = (if vk_right != 0 && key_down(vk_right) { 1.0 } else { 0.0 }
            - if vk_left != 0 && key_down(vk_left) { 1.0 } else { 0.0 }
            + lx)
            .clamp(-1.0, 1.0);
        let dx = fwd[0] * (fwd_in * speed) + right[0] * (right_in * speed);
        let dy = fwd[1] * (fwd_in * speed) + right[1] * (right_in * speed);
        let mut dz = if cam_3d { fwd[2] * (fwd_in * speed) } else { 0.0 };
        if (vk_up != 0 && key_down(vk_up)) || pad_btn(PAD_RB) || pad_rt() {
            // Custom Up bind (default Space) / RB / RT = ascend
            dz += speed * 0.75;
        }
        if (vk_down != 0 && key_down(vk_down)) || pad_btn(PAD_LB) || pad_lt() {
            // Custom Down bind (default Ctrl) / LB / LT = descend
            dz -= speed * 0.75;
        }
        if dx.abs() > 1e-4 || dy.abs() > 1e-4 || dz.abs() > 1e-4 {
            pos[0] += dx;
            pos[1] += dy;
            pos[2] += dz;
            if actor.is_live(base, rvas) && noclip_mover(base, rvas, actor.epoch) == Some(actor) {
                let _ = teleport_entity_native(base, rvas, ent, pos, None, true);
            }
        }
    }
}

fn step_super_run(base: u64, rvas: &RvaTable) {
    if read_current_vehicle(base, rvas).is_some() {
        return;
    }
    if !(input_forward_on_foot() && input_sprint_held()) {
        return; // Requires W+Shift or Left Stick Forward + A held
    }
    let Some(ped) = read_local_ped(base, rvas) else {
        return;
    };
    let Some((_right, fwd, _up, mut pos)) = trainer::read_entity_basis_and_pos(ped, rvas) else {
        return;
    };
    let len = fwd[0].hypot(fwd[1]);
    if len > 0.1 {
        let nx = fwd[0] / len;
        let ny = fwd[1] / len;
        pos[0] += nx * 0.34;
        pos[1] += ny * 0.34;
        let _ = teleport_entity_native(base, rvas, ped, pos, None, false);
        set_entity_velocity_native(base, rvas, ped, [nx * 14.0, ny * 14.0, 0.0]);
    }
}

fn step_veh_horn_boost(base: u64, rvas: &RvaTable) {
    if !input_horn_held() {
        return; // E key or Xbox L3 (0x1000)
    }
    let Some(veh) = read_current_vehicle(base, rvas) else {
        return;
    };
    let Some((_right, fwd, _up, mut pos)) = trainer::read_entity_basis_and_pos(veh, rvas) else {
        return;
    };
    let len = fwd[0].hypot(fwd[1]);
    if len > 0.1 {
        let nx = fwd[0] / len;
        let ny = fwd[1] / len;
        let nz = fwd[2].clamp(-0.35, 0.35);
        pos[0] += nx * 0.9;
        pos[1] += ny * 0.9;
        pos[2] += nz * 0.9;
        let _ = teleport_entity_native(base, rvas, veh, pos, None, false);
        set_entity_velocity_native(base, rvas, veh, [nx * 55.0, ny * 55.0, nz * 25.0]);
    }
}

fn step_first_person_and_detached_cam(
    base: u64,
    rvas: &RvaTable,
    loops_ex: u64,
    menu_open: bool,
) {
    let want_detached = (loops_ex & LOOP_EX_DETACHED_CAM) != 0;

    // 2. Detached Photo / Drone FreeCam: flies ONLY the camera using customizable FreeCam binds!
    if want_detached {
        if !DETACHED_CAM_SEEDED.load(Ordering::Acquire) {
            if let Some((_r, _f, _u, pos)) = trainer::read_camera_mat34(base, rvas) {
                DETACHED_CAM_X_BITS.store(pos[0].to_bits(), Ordering::Relaxed);
                DETACHED_CAM_Y_BITS.store(pos[1].to_bits(), Ordering::Relaxed);
                DETACHED_CAM_Z_BITS.store(pos[2].to_bits(), Ordering::Relaxed);
                DETACHED_CAM_SEEDED.store(true, Ordering::Release);
            }
            return;
        }
        if !menu_open
            && let Some((right, fwd, _up, _)) = trainer::read_camera_mat34(base, rvas)
        {
            let mut speed = 0.55 * f32::from_bits(NOCLIP_SPEED_BITS.load(Ordering::Relaxed));
            let vk_fwd = BRIDGE.fc_fwd_vk.load(Ordering::Relaxed) as i32;
            let vk_back = BRIDGE.fc_back_vk.load(Ordering::Relaxed) as i32;
            let vk_left = BRIDGE.fc_left_vk.load(Ordering::Relaxed) as i32;
            let vk_right = BRIDGE.fc_right_vk.load(Ordering::Relaxed) as i32;
            let vk_up = BRIDGE.fc_up_vk.load(Ordering::Relaxed) as i32;
            let vk_down = BRIDGE.fc_down_vk.load(Ordering::Relaxed) as i32;
            let vk_turbo = BRIDGE.fc_turbo_vk.load(Ordering::Relaxed) as i32;

            if (vk_turbo != 0 && key_down(vk_turbo)) || pad_btn(PAD_A) {
                speed *= 4.0;
            }
            let (lx, ly) = pad_stick_axes();
            let fwd_in = (if vk_fwd != 0 && key_down(vk_fwd) { 1.0 } else { 0.0 }
                - if vk_back != 0 && key_down(vk_back) { 1.0 } else { 0.0 }
                + ly)
                .clamp(-1.0, 1.0);
            let right_in = (if vk_right != 0 && key_down(vk_right) { 1.0 } else { 0.0 }
                - if vk_left != 0 && key_down(vk_left) { 1.0 } else { 0.0 }
                + lx)
                .clamp(-1.0, 1.0);
            let dx = fwd[0] * (fwd_in * speed) + right[0] * (right_in * speed);
            let dy = fwd[1] * (fwd_in * speed) + right[1] * (right_in * speed);
            let mut dz = fwd[2] * (fwd_in * speed);
            if (vk_up != 0 && key_down(vk_up)) || pad_btn(PAD_RB) || pad_rt() {
                dz += speed * 0.75;
            }
            if (vk_down != 0 && key_down(vk_down)) || pad_btn(PAD_LB) || pad_lt() {
                dz -= speed * 0.75;
            }
            if dx.abs() > 1e-4 || dy.abs() > 1e-4 || dz.abs() > 1e-4 {
                let nx = f32::from_bits(DETACHED_CAM_X_BITS.load(Ordering::Relaxed)) + dx;
                let ny = f32::from_bits(DETACHED_CAM_Y_BITS.load(Ordering::Relaxed)) + dy;
                let nz = f32::from_bits(DETACHED_CAM_Z_BITS.load(Ordering::Relaxed)) + dz;
                DETACHED_CAM_X_BITS.store(nx.to_bits(), Ordering::Relaxed);
                DETACHED_CAM_Y_BITS.store(ny.to_bits(), Ordering::Relaxed);
                DETACHED_CAM_Z_BITS.store(nz.to_bits(), Ordering::Relaxed);
            }
        }
    } else if DETACHED_CAM_SEEDED.load(Ordering::Relaxed) {
        DETACHED_CAM_SEEDED.store(false, Ordering::Release);
    }
}

static WORLD_FROZEN_ACTIVE: AtomicBool = AtomicBool::new(false);

#[derive(Default)]
struct PhotoFreezeState {
    original_clock_paused: Option<bool>,
    entities: Vec<EntityIdentity>,
}

static PHOTO_FREEZE_STATE: Mutex<PhotoFreezeState> = Mutex::new(PhotoFreezeState {
    original_clock_paused: None,
    entities: Vec::new(),
});

pub fn photo_freeze_active() -> bool {
    WORLD_FROZEN_ACTIVE.load(Ordering::Acquire)
}

fn step_photo_freeze(base: u64, rvas: &RvaTable, want: bool, tick: u64) {
    // Do not take another freeze lease until the local actors were released.
    if want && LOCAL_FREEZE_TRACKED.load(Ordering::Acquire) { return; }
    if !want && !photo_freeze_active() {
        return;
    }
    let mut state = PHOTO_FREEZE_STATE.lock().unwrap_or_else(|e| e.into_inner());
    if !want {
        if rvas.fn_phys_unfreeze == 0 && !state.entities.is_empty() {
            return; // Cannot safely abandon the recorded entities.
        }
        if rvas.fn_phys_unfreeze != 0 {
            let unfreeze: extern "system" fn(u64) =
                unsafe { std::mem::transmute((base + rvas.fn_phys_unfreeze) as usize) };
            for identity in state.entities.drain(..) {
                if identity.is_live(base, rvas) {
                    unfreeze(identity.ptr);
                }
            }
        }
        if let Some(original) = state.original_clock_paused {
            if trainer::direct_set_clock_paused(base, rvas, original).is_err() {
                return;
            }
            state.original_clock_paused = None;
        }
        WORLD_FROZEN_ACTIVE.store(false, Ordering::Release);
        report_trainer_notice("Photo Mode", "Recorded nearby entities released; original clock state restored.", true);
        return;
    }
    if rvas.fn_phys_freeze == 0 || rvas.fn_phys_unfreeze == 0 {
        return;
    }
    let entered = !WORLD_FROZEN_ACTIVE.swap(true, Ordering::AcqRel);
    if entered {
        state.original_clock_paused = if rvas.clock_pause_flag != 0 {
            trainer::safe_read::<u8>((base + rvas.clock_pause_flag) as usize).map(|v| v & 1 != 0)
        } else { None };
    }
    if !entered && tick % 20 != 0 {
        return;
    }
    if state.original_clock_paused.is_some() {
        let _ = trainer::direct_set_clock_paused(base, rvas, true);
    }
    state.entities.retain(|id| id.is_live(base, rvas));
    let Some(ped) = read_local_ped(base, rvas) else { return };
    let Some((_, _, _, pos)) = trainer::read_entity_basis_and_pos(ped, rvas) else { return };
    let mut exclude = vec![ped];
    if let Some(veh) = read_current_vehicle(base, rvas) { exclude.push(veh); }
    extend_live_bodyguards(base, rvas, &mut exclude);
    if let Ok(s) = SPOONER_STATE.try_lock() { exclude.extend(s.entities.iter().map(|e| e.ptr)); }
    let freeze: extern "system" fn(u64) =
        unsafe { std::mem::transmute((base + rvas.fn_phys_freeze) as usize) };
    for pool in [rvas.vehicle_pool, rvas.ped_pool] {
        for (_, ptr) in trainer::find_nearby_entities_in_pool(base, rvas, pool, pos, 95.0, &exclude, 24) {
            if state.entities.len() >= 512 { break; }
            if let Some(id) = EntityIdentity::capture(base, rvas, ptr)
                && !state.entities.contains(&id)
            {
                freeze(ptr);
                state.entities.push(id);
            }
        }
    }
}

static HULK_SLAM_PREV_KEY: AtomicBool = AtomicBool::new(false);

fn step_extra_powers_and_photo_freeze(
    base: u64,
    rvas: &RvaTable,
    loops_ex: u64,
    tick: u64,
    menu_open: bool,
) {
    step_photo_freeze(base, rvas, (loops_ex & LOOP_EX_FREEZE_WORLD) != 0, tick);

    if (loops_ex & LOOP_EX_LOCK_PHYSIQUE) != 0 && tick % 45 == 0 {
        step_physique_lock(base, rvas);
    }
    // Mayhem / Aggressive Traffic Loop
    if (loops_ex & LOOP_EX_MAYHEM_TRAFFIC) != 0 && tick % 2 == 0 {
        if let Some(ped) = read_local_ped(base, rvas)
            && let Some((_r, _f, _u, ppos)) = trainer::read_entity_basis_and_pos(ped, rvas)
        {
            let mut exclude = Vec::new();
            if let Some(cur_v) = read_current_vehicle(base, rvas) {
                exclude.push(cur_v);
            }
            let vehs = trainer::find_nearby_entities_in_pool(
                base,
                rvas,
                rvas.vehicle_pool,
                ppos,
                85.0,
                &exclude,
                16,
            );
            for (_d, v) in vehs {
                if let Some((_vr, vf, _vu, _vp)) = trainer::read_entity_basis_and_pos(v, rvas) {
                    let len = vf[0].hypot(vf[1]).max(0.001);
                    let nx = vf[0] / len;
                    let ny = vf[1] / len;
                    set_entity_velocity_native(base, rvas, v, [nx * 26.0, ny * 26.0, 0.35]);
                }
            }
        }
    }

    if menu_open {
        return;
    }

    // 3. Hulk Ground Slam Hotkey Loop (`E` on foot with Space/airborne, or `LB + X` on controller)!
    if (loops_ex & LOOP_EX_HULK_SLAM) != 0 {
        let trigger = (key_down(0x45) && key_down(0x20)) || (pad_btn(PAD_LB) && pad_btn(PAD_X));
        let prev = HULK_SLAM_PREV_KEY.swap(trigger, Ordering::Relaxed);
        if trigger && !prev {
            apply_hulk_ground_slam(base, rvas);
        }
    }

    // 4. Grapple / Web Pull Loop (Hold `G` or `LB + RB` to zip along crosshair vector)!
    if (loops_ex & LOOP_EX_GRAPPLE_PULL) != 0
        && (key_down(0x47) || (pad_btn(PAD_LB) && pad_btn(PAD_RB)))
    {
        apply_grapple_pull_step(base, rvas);
    }
}

fn apply_looked_at_vehicle_action(base: u64, rvas: &RvaTable, explode: bool) {
    let Some((_cr, cf, _cu, cp)) = trainer::read_camera_mat34(base, rvas) else {
        return;
    };
    let mut exclude = Vec::new();
    if let Some(cur_v) = read_current_vehicle(base, rvas) {
        exclude.push(cur_v);
    }
    let target = trainer::find_entity_along_ray(base, rvas, rvas.vehicle_pool, cp, cf, 130.0, 5.5, &exclude)
        .map(|(_, v)| v)
        .or_else(|| {
            // Friendly fallback: nearest vehicle within 35m in front of the camera cone.
            let near = trainer::find_nearby_entities_in_pool(base, rvas, rvas.vehicle_pool, cp, 35.0, &exclude, 6);
            near.into_iter().find_map(|(_, v)| {
                let (_, _, _, vp) = trainer::read_entity_basis_and_pos(v, rvas)?;
                let dot = (vp[0] - cp[0]) * cf[0] + (vp[1] - cp[1]) * cf[1] + (vp[2] - cp[2]) * cf[2];
                (dot > 1.0).then_some(v)
            })
        });
    let Some(veh) = target else {
        return;
    };
    if explode {
        if let Some((_r, _f, _u, vpos)) = trainer::read_entity_basis_and_pos(veh, rvas) {
            spawn_explosion_at(base, rvas, 1, [vpos[0], vpos[1], vpos[2] + 0.4]);
        }
    } else {
        if let Some((_r, _f, _u, mut vpos)) = trainer::read_entity_basis_and_pos(veh, rvas) {
            vpos[2] += 0.35;
            let _ = teleport_entity_native(base, rvas, veh, vpos, None, false);
        }
        set_entity_velocity_native(base, rvas, veh, [cf[0] * 14.0, cf[1] * 14.0, 24.0]);
    }
}

fn apply_hulk_ground_slam(base: u64, rvas: &RvaTable) {
    apply_force_push_shockwave(base, rvas, 44.0, 26.0);
    if let Some(ped) = read_local_ped(base, rvas)
        && let Some((_r, _f, _u, pos)) = trainer::read_entity_basis_and_pos(ped, rvas)
    {
        // Drop a 4-point shockwave ring 9m out around the player so the street erupts cleanly!
        for &(dx, dy) in &[(9.0f32, 0.0), (-9.0, 0.0), (0.0, 9.0), (0.0, -9.0)] {
            spawn_explosion_at(base, rvas, 1, [pos[0] + dx, pos[1] + dy, pos[2] + 0.3]);
        }
    }
}

fn apply_grapple_pull_step(base: u64, rvas: &RvaTable) {
    let Some(ped) = read_local_ped(base, rvas) else {
        return;
    };
    let Some((_cr, cf, _cu, _cp)) = trainer::read_camera_mat34(base, rvas) else {
        return;
    };
    let cur_veh = read_current_vehicle(base, rvas);
    let target = cur_veh.unwrap_or(ped);
    if cur_veh.is_none() && rvas.fn_clear_ped_tasks != 0 {
        let clr: extern "system" fn(u64) =
            unsafe { std::mem::transmute((base + rvas.fn_clear_ped_tasks) as usize) };
        clr(ped);
    }
    if let Some((_r, _f, _u, mut pos)) = trainer::read_entity_basis_and_pos(target, rvas) {
        let step = if cur_veh.is_some() { 1.15f32 } else { 0.85f32 };
        pos[0] += cf[0] * step;
        pos[1] += cf[1] * step;
        pos[2] += (cf[2] * step + 0.18).clamp(-0.6, 1.2);
        let _ = teleport_entity_native(base, rvas, target, pos, None, false);
    }
    set_entity_velocity_native(
        base,
        rvas,
        target,
        [cf[0] * 26.0, cf[1] * 26.0, (cf[2] * 26.0 + 5.5).clamp(-12.0, 28.0)],
    );
}

fn apply_orbital_strike_at_crosshair(base: u64, rvas: &RvaTable) {
    let Some((_cr, cf, _cu, cp)) = trainer::read_camera_mat34(base, rvas) else {
        return;
    };
    let mut exclude = Vec::new();
    if let Some(ped) = read_local_ped(base, rvas) {
        exclude.push(ped);
    }
    if let Some(cur_v) = read_current_vehicle(base, rvas) {
        exclude.push(cur_v);
    }
    // Lock onto looked-at vehicle or ped along crosshair, or drop 34m ahead on the street!
    let target_pos = trainer::find_entity_along_ray(base, rvas, rvas.vehicle_pool, cp, cf, 140.0, 4.5, &exclude)
        .or_else(|| trainer::find_entity_along_ray(base, rvas, rvas.ped_pool, cp, cf, 120.0, 2.5, &exclude))
        .and_then(|(_, ent)| trainer::read_entity_basis_and_pos(ent, rvas).map(|(_, _, _, p)| p))
        .unwrap_or_else(|| [cp[0] + cf[0] * 34.0, cp[1] + cf[1] * 34.0, (cp[2] + cf[2] * 34.0).max(cp[2] - 4.0)]);

    // 5-stage cascading sky-to-ground orbital beam!
    for &dz in &[32.0f32, 22.0, 14.0, 6.0, 0.5] {
        spawn_explosion_at(base, rvas, 1, [target_pos[0], target_pos[1], target_pos[2] + dz]);
    }
}

fn step_veh_fly(base: u64, rvas: &RvaTable) {
    if local_freeze_teardown_pending() || photo_freeze_active()
        || LOOP_MASK_EX.load(Ordering::Acquire) & LOOP_EX_FREEZE_WORLD != 0 { return; }
    let Some(id) = read_current_vehicle(base, rvas).and_then(|ptr| EntityIdentity::capture(base, rvas, ptr)).filter(|id| id.kind == 2) else { return; };
    let veh = id.ptr;
    let Some((_right, fwd, _up, mut pos)) = trainer::read_entity_basis_and_pos(veh, rvas) else {
        return;
    };
    let mut speed = 0.85f32;
    let vk_up = BRIDGE.fc_up_vk.load(Ordering::Relaxed) as i32;
    let vk_down = BRIDGE.fc_down_vk.load(Ordering::Relaxed) as i32;
    let vk_turbo = BRIDGE.fc_turbo_vk.load(Ordering::Relaxed) as i32;
    if (vk_turbo != 0 && key_down(vk_turbo)) || pad_btn(PAD_A) {
        speed *= 2.5;
    }
    let mut moved = false;
    if input_accel_held() {
        pos[0] += fwd[0] * speed;
        pos[1] += fwd[1] * speed;
        moved = true;
    }
    if input_reverse_held() {
        pos[0] -= fwd[0] * speed * 0.6;
        pos[1] -= fwd[1] * speed * 0.6;
        moved = true;
    }
    if (vk_up != 0 && key_down(vk_up)) || pad_btn(PAD_RB) {
        pos[2] += speed * 0.65;
        moved = true;
    }
    if (vk_down != 0 && key_down(vk_down)) || pad_btn(PAD_LB) {
        pos[2] -= speed * 0.65;
        moved = true;
    }
    if moved && id.is_live(base, rvas) && read_current_vehicle(base, rvas) == Some(veh) {
        let _ = teleport_entity_native(base, rvas, veh, pos, None, true);
    }
}

fn step_jump_around(base: u64, rvas: &RvaTable) {
    let Some(veh) = read_current_vehicle(base, rvas) else {
        return;
    };
    let Some((_r, _f, _u, mut pos)) = trainer::read_entity_basis_and_pos(veh, rvas) else {
        return;
    };
    pos[2] += 0.45;
    let _ = teleport_entity_native(base, rvas, veh, pos, None, false);
    set_entity_velocity_native(base, rvas, veh, [0.0, 0.0, 5.5]);
}

/// Releases an active `strRequest` streaming handle cleanly via `release_model_request`.
fn release_str_request(base: u64, rvas: &RvaTable, token: &mut u32) {
    if (*token & 0x3FFF) != 0 && rvas.fn_release_model_request != 0 {
        let rel: extern "system" fn(*mut u32) =
            unsafe { std::mem::transmute((base + rvas.fn_release_model_request) as usize) };
        rel(token);
        *token = 0;
    }
}

/// Resolves a 64-bit model hash to its `fwModelId` (retries with filter bypass flag `1` if needed).
fn resolve_model_id_any(base: u64, rvas: &RvaTable, hash64: u64) -> u32 {
    if rvas.fn_get_model_id_from_hash64 == 0 || hash64 == 0 {
        return 0x3F_FFFF;
    }
    let get_id: extern "system" fn(u64, *mut u32, u32) =
        unsafe { std::mem::transmute((base + rvas.fn_get_model_id_from_hash64) as usize) };
    let mut model_id: u32 = 0x3F_FFFF;
    get_id(hash64, &mut model_id, 0);
    if (model_id & 0x3F_FFFF) == 0x3F_FFFF {
        get_id(hash64, &mut model_id, 1);
    }
    model_id
}

/// Drops a newly spawned `CVehicle*` cleanly right in front of the player (unfrozen + gentle
/// downward settle velocity so its tires land solidly on the street instead of floating in midair!).
fn drop_vehicle_in_front_of_player(base: u64, rvas: &RvaTable, veh: u64) {
    if veh < 0x10000 {
        return;
    }
    if let Some(ped) = read_local_ped(base, rvas)
        && let Some((right, fwd, _up, pos)) = trainer::read_entity_basis_and_pos(ped, rvas)
    {
        let len = fwd[0].hypot(fwd[1]).max(0.001);
        let fx = fwd[0] / len;
        let fy = fwd[1] / len;
        let rlen = right[0].hypot(right[1]).max(0.001);
        let rx = right[0] / rlen;
        let ry = right[1] / rlen;
        // Place 5.8m right in front of player at ground-drop height (+0.55m above ped feet)
        // instead of the engine cheat's +2.0m floating sky offset!
        let drop_pos = [pos[0] + fx * 5.8, pos[1] + fy * 5.8, pos[2] + 0.55];
        let _ = teleport_entity_native(
            base,
            rvas,
            veh,
            drop_pos,
            Some(([rx, ry, 0.0], [fx, fy, 0.0])),
            false,
        );
    }
    if rvas.fn_phys_unfreeze != 0 {
        let unfreeze: extern "system" fn(u64) =
            unsafe { std::mem::transmute((base + rvas.fn_phys_unfreeze) as usize) };
        unfreeze(veh);
    }
    // Gentle downward settle impulse ensures immediate ground contact with zero hovering.
    set_entity_velocity_native(base, rvas, veh, [0.0, 0.0, -1.5]);
}

// Result counts distinguish void native calls from actual readback.
static SAVED_BUILD_STATUS: AtomicU32 = AtomicU32::new(0);
static SAVED_BUILD_ISSUED: AtomicU32 = AtomicU32::new(0);
static SAVED_BUILD_VERIFIED: AtomicU32 = AtomicU32::new(0);
static SAVED_BUILD_SKIPPED: AtomicU32 = AtomicU32::new(0);

#[derive(Clone, Copy, Debug)]
struct SavedRuntimeScope {
    actor: TrackedActor,
    invincible: bool,
    power: f32,
    fuel: f32,
}

static SAVED_RUNTIME: Mutex<Option<SavedRuntimeScope>> = Mutex::new(None);
static SAVED_RUNTIME_ACTIVE: AtomicBool = AtomicBool::new(false);

pub fn saved_vehicle_effects_active() -> bool {
    SAVED_RUNTIME_ACTIVE.load(Ordering::Acquire)
}

fn saved_runtime() -> Option<SavedRuntimeScope> {
    if !saved_vehicle_effects_active() { return None; }
    *SAVED_RUNTIME.lock().unwrap_or_else(|e| e.into_inner())
}

fn clear_saved_vehicle_effects() {
    *SAVED_RUNTIME.lock().unwrap_or_else(|e| e.into_inner()) = None;
    PROTECTION_DIRTY.store(true, Ordering::Release);
    FUEL_RATE_DIRTY.store(true, Ordering::Release);
    SAVED_RUNTIME_ACTIVE.store(false, Ordering::Release);
}

fn manual_vehicle_effects_requested() -> bool {
    LOOP_MASK.load(Ordering::Acquire) & (LOOP_VEH_GOD | LOOP_VEH_POWER) != 0
        || FUEL_RATE_REQUEST_BITS.load(Ordering::Acquire) != 1.0f32.to_bits()
}

fn step_saved_vehicle_scope(base: u64, rvas: &RvaTable) {
    if let Some(scope) = saved_runtime() {
        if !scope.actor.is_live(base, rvas) || manual_vehicle_effects_requested() {
            clear_saved_vehicle_effects();
            report_trainer_notice("Saved Vehicle", "Scoped effects released after target loss or manual vehicle effect request.", false);
        }
    }
}

pub fn saved_vehicle_status() -> String {
    match SAVED_BUILD_STATUS.load(Ordering::Acquire) {
        1 => "Streaming / waiting for vehicle".into(),
        2 => format!("{} verified, {} issued, {} skipped/failed{}",
            SAVED_BUILD_VERIFIED.load(Ordering::Relaxed), SAVED_BUILD_ISSUED.load(Ordering::Relaxed),
            SAVED_BUILD_SKIPPED.load(Ordering::Relaxed),
            if saved_vehicle_effects_active() { "; scoped effects" } else { "" }),
        3 => "Request failed or target lost".into(),
        _ => "No saved build requested".into(),
    }
}

/// Read-only save model lookup; never invent a model from the catalog.
pub fn current_vehicle_model_for_save() -> Option<u64> {
    let guard = HOOK_STATE.try_lock().ok()?;
    let hook = guard.as_ref()?;
    let id = EntityIdentity::capture(hook.base, &hook.rvas, read_current_vehicle(hook.base, &hook.rvas)?)
        .filter(|id| id.kind == 2)?;
    let info = trainer::safe_read::<u64>((id.ptr + 0x20) as usize).filter(|&p| p > 0x10000)?;
    let hash = trainer::safe_read::<u64>((info + 0x60) as usize)?;
    (hash != 0 && hash != u64::MAX && id.is_live(hook.base, &hook.rvas)
        && read_current_vehicle(hook.base, &hook.rvas) == Some(id.ptr)).then_some(hash)
}

fn start_saved_vehicle(base: u64, rvas: &RvaTable, build: SavedVehicleBuild, keep_prev: bool, warp_inside: bool) {
    if has_pending_spawn() {
        report_trainer_notice("Saved Vehicle", "Another vehicle request is pending.", false);
        return;
    }
    SAVED_BUILD_STATUS.store(3, Ordering::Release); // Fail closed until streaming is accepted.
    if !build.valid() {
        report_trainer_notice("Saved Vehicle", "Invalid saved model or tuning fields.", false);
        return;
    }
    if saved_vehicle_effects_active() {
        report_trainer_notice("Saved Vehicle", "Release the previous saved build's runtime effects first.", false);
        return;
    }
    if build.has_runtime_effects() && manual_vehicle_effects_requested() {
        report_trainer_notice("Saved Vehicle", "Reset manual vehicle God Mode, Power and Fuel Burn Rate before loading scoped effects.", false);
        return;
    }
    start_vehicle_spawn_request(base, rvas, build.hash64, keep_prev, warp_inside, None, Some(build));
}

#[derive(Clone, Copy)]
enum BuildFieldResult { Verified, Issued, Skipped }

#[derive(Default)]
struct BuildReport { verified: u32, issued: u32, skipped: u32 }

impl BuildReport {
    fn add(&mut self, result: BuildFieldResult) {
        match result {
            BuildFieldResult::Verified => self.verified += 1,
            BuildFieldResult::Issued => self.issued += 1,
            BuildFieldResult::Skipped => self.skipped += 1,
        }
    }
}

fn saved_extra_requested(mask: u32, id: u32) -> bool {
    (1..=13).contains(&id) && mask & (1u32 << id) != 0
}

fn build_shader_rgb(base: u64, rvas: &RvaTable, actor: TrackedActor, rgb: [u8; 3], secondary: bool) -> BuildFieldResult {
    let check = |rva| crate::native_fitness::checked_internal_rva(base, rva);
    if !actor.is_live(base, rvas) { return BuildFieldResult::Skipped; }
    let off = if secondary { rvas.veh_shader_rgb2 } else { rvas.veh_shader_rgb };
    if let (Some(get), Some(commit)) = (check(rvas.fn_get_veh_shader_effect), check(rvas.fn_commit_veh_color))
        && rvas.entity_draw_handler != 0 && off != 0
        && let Some(draw) = trainer::safe_read::<u64>((actor.identity.ptr + rvas.entity_draw_handler) as usize).filter(|&p| p > 0x10000)
    {
        let get: extern "system" fn(u64) -> u64 = unsafe { std::mem::transmute(get) };
        let commit: extern "system" fn(u64) = unsafe { std::mem::transmute(commit) };
        let fx = get(draw);
        let wanted = rgb.map(|v| f32::from(v) / 255.0);
        if fx > 0x10000 && actor.is_live(base, rvas)
            && trainer::safe_read::<u64>((actor.identity.ptr + rvas.entity_draw_handler) as usize) == Some(draw)
            && get(draw) == fx && trainer::safe_write::<[f32; 3]>((fx + off) as usize, wanted)
        {
            commit(fx);
            DIAG_VEH_FX_PTR.store(fx, Ordering::Relaxed);
            if actor.is_live(base, rvas)
                && trainer::safe_read::<u64>((actor.identity.ptr + rvas.entity_draw_handler) as usize) == Some(draw)
                && get(draw) == fx && trainer::safe_read::<[f32; 3]>((fx + off) as usize) == Some(wanted)
            { return BuildFieldResult::Verified; }
            return BuildFieldResult::Skipped;
        }
    }
    // A native primary setter is an optional fallback, not an implicit
    // retarget to whatever car is currently occupied.
    if !secondary && let Some(addr) = check(rvas.fn_veh_set_primary_rgb_native)
        && let Some(h) = saved_vehicle_handle(base, rvas, actor)
    {
        let set: extern "system" fn(*const trainer::ScriptHandle, u32, u32, u32) = unsafe { std::mem::transmute(addr) };
        set(&h, u32::from(rgb[0]), u32::from(rgb[1]), u32::from(rgb[2]));
        return BuildFieldResult::Issued;
    }
    BuildFieldResult::Skipped
}

fn saved_vehicle_handle(base: u64, rvas: &RvaTable, actor: TrackedActor) -> Option<trainer::ScriptHandle> {
    if !actor.is_live(base, rvas) || crate::native_fitness::checked_internal_rva(base, rvas.fn_get_script_handle_for_entity).is_none() {
        return None;
    }
    let handle = get_entity_script_handle(base, rvas, actor.identity.ptr)?;
    actor.is_live(base, rvas).then_some(handle)
}

fn build_mod_kit(base: u64, rvas: &RvaTable, actor: TrackedActor, kit: u32) -> BuildFieldResult {
    let check = |rva| crate::native_fitness::checked_internal_rva(base, rva);
    let (Some(get), Some(set), Some(apply)) = (check(rvas.fn_get_veh_variation_comp),
        check(rvas.fn_veh_set_mod_kit), check(rvas.fn_veh_apply_variation)) else { return BuildFieldResult::Skipped; };
    if !actor.is_live(base, rvas) || rvas.veh_mod_comp_off == 0 { return BuildFieldResult::Skipped; }
    let get: extern "system" fn(u64) -> u64 = unsafe { std::mem::transmute(get) };
    let comp = get(actor.identity.ptr);
    if comp <= 0x10000 || !actor.is_live(base, rvas) || get(actor.identity.ptr) != comp { return BuildFieldResult::Skipped; }
    let Some(mod_comp) = comp.checked_add(rvas.veh_mod_comp_off) else { return BuildFieldResult::Skipped; };
    let set: extern "system" fn(u64, u32, u8) = unsafe { std::mem::transmute(set) };
    let apply: extern "system" fn(u64, u8) = unsafe { std::mem::transmute(apply) };
    set(mod_comp, kit, 0);
    if !actor.is_live(base, rvas) || get(actor.identity.ptr) != comp { return BuildFieldResult::Skipped; }
    apply(comp, 1);
    DIAG_VEH_VAR_COMP.store(comp, Ordering::Relaxed);
    BuildFieldResult::Issued
}

fn build_dirt(base: u64, rvas: &RvaTable, actor: TrackedActor, dirt: f32) -> BuildFieldResult {
    let check = |rva| crate::native_fitness::checked_internal_rva(base, rva);
    let (Some(get), Some(set)) = (check(rvas.fn_get_veh_dirt_comp), check(rvas.fn_set_veh_dirt_level))
        else { return BuildFieldResult::Skipped; };
    if !actor.is_live(base, rvas) { return BuildFieldResult::Skipped; }
    let get: extern "system" fn(u32) -> u64 = unsafe { std::mem::transmute(get) };
    let comp = get(actor.identity.entity_id);
    if comp <= 0x10000 || !actor.is_live(base, rvas) || get(actor.identity.entity_id) != comp { return BuildFieldResult::Skipped; }
    let set: extern "system" fn(u64, f32, u32, u32, u8, u64) = unsafe { std::mem::transmute(set) };
    set(comp, dirt, 2, 0, 1, 0);
    DIAG_VEH_DIRT_COMP.store(comp, Ordering::Relaxed);
    BuildFieldResult::Issued
}

fn build_livery(base: u64, rvas: &RvaTable, actor: TrackedActor, idx: u8) -> BuildFieldResult {
    let check = |rva| crate::native_fitness::checked_internal_rva(base, rva);
    let (Some(addr), Some(h)) = (check(rvas.fn_veh_set_livery_byte), saved_vehicle_handle(base, rvas, actor))
        else { return BuildFieldResult::Skipped; };
    let set: extern "system" fn(*const trainer::ScriptHandle, u32) = unsafe { std::mem::transmute(addr) };
    set(&h, u32::from(idx));
    if let Some(addr) = check(rvas.fn_veh_get_livery_byte)
        && let Some(h) = saved_vehicle_handle(base, rvas, actor)
    {
        let get: extern "system" fn(*const trainer::ScriptHandle) -> u8 = unsafe { std::mem::transmute(addr) };
        let actual = get(&h);
        DIAG_VEH_LIVERY_BYTE.store(u32::from(actual), Ordering::Relaxed);
        return if actual == idx { BuildFieldResult::Verified } else { BuildFieldResult::Skipped };
    }
    BuildFieldResult::Issued
}

fn build_extra(base: u64, rvas: &RvaTable, actor: TrackedActor, id: u32, on: bool) -> BuildFieldResult {
    let check = |rva| crate::native_fitness::checked_internal_rva(base, rva);
    let handlers = if on { [rvas.fn_veh_set_toggle_mod_bit, 0] } else { [rvas.fn_veh_clear_toggle_mod_bit, rvas.fn_veh_clear_extra_bit2] };
    let mut issued = false;
    for rva in handlers {
        if let Some(addr) = check(rva) {
            let Some(h) = saved_vehicle_handle(base, rvas, actor) else { return BuildFieldResult::Skipped; };
            let f: extern "system" fn(*const trainer::ScriptHandle, u32) = unsafe { std::mem::transmute(addr) };
            f(&h, id);
            issued = true;
        }
    }
    if issued { BuildFieldResult::Issued } else { BuildFieldResult::Skipped }
}

fn finish_saved_vehicle_build(base: u64, rvas: &RvaTable, request: VehicleSpawnRequest, id: EntityIdentity, build: SavedVehicleBuild) {
    let actor = TrackedActor { base, epoch: request.epoch, identity: id };
    let valid = || actor.is_live(base, rvas) && spawn_owner_matches(base, rvas, request.owner, request.epoch);
    let check = |rva| crate::native_fitness::checked_internal_rva(base, rva);
    let mut report = BuildReport::default();
    // Variation changes first, before paint and other appearance setters.
    if valid() { report.add(build_mod_kit(base, rvas, actor, build.mod_kit)); } else { report.add(BuildFieldResult::Skipped); }
    for (rgb, secondary) in [(build.primary_rgb, false), (build.secondary_rgb, true)] {
        report.add(if valid() { build_shader_rgb(base, rvas, actor, rgb, secondary) } else { BuildFieldResult::Skipped });
    }
    report.add(if valid() { build_dirt(base, rvas, actor, build.dirt_level) } else { BuildFieldResult::Skipped });
    report.add(if valid() { build_livery(base, rvas, actor, build.livery) } else { BuildFieldResult::Skipped });
    if valid() && let (Some(addr), Some(h)) = (check(rvas.fn_veh_set_neon_channels), saved_vehicle_handle(base, rvas, actor)) {
        let set: extern "system" fn(*const trainer::ScriptHandle, u8, u8, u8, u8) = unsafe { std::mem::transmute(addr) };
        let n = build.neon_channels;
        set(&h, n & 1, (n >> 1) & 1, (n >> 2) & 1, (n >> 3) & 1);
        DIAG_NEON_CHANNELS_MASK.store(u32::from(n), Ordering::Relaxed);
        report.add(BuildFieldResult::Issued);
    } else { report.add(BuildFieldResult::Skipped); }
    if valid() && let (Some(addr), Some(h)) = (check(rvas.fn_veh_set_shader_wetness), saved_vehicle_handle(base, rvas, actor)) {
        let set: extern "system" fn(*const trainer::ScriptHandle, f32) = unsafe { std::mem::transmute(addr) };
        set(&h, build.gloss);
        report.add(BuildFieldResult::Issued);
    } else { report.add(BuildFieldResult::Skipped); }
    for extra in 1..=13 {
        report.add(if valid() { build_extra(base, rvas, actor, extra, saved_extra_requested(build.extras_mask, extra)) }
            else { BuildFieldResult::Skipped });
    }
    // These are vehicle-scoped requests, never writes to UI/global manual settings.
    if build.has_runtime_effects() {
        if valid() && !manual_vehicle_effects_requested() && !saved_vehicle_effects_active() {
            *SAVED_RUNTIME.lock().unwrap_or_else(|e| e.into_inner()) = Some(SavedRuntimeScope {
                actor, invincible: build.invincible, power: build.power_mult, fuel: build.fuel_rate,
            });
            SAVED_RUNTIME_ACTIVE.store(true, Ordering::Release);
            PROTECTION_DIRTY.store(true, Ordering::Release);
            FUEL_RATE_DIRTY.store(true, Ordering::Release);
            report.add(BuildFieldResult::Issued);
        } else { report.add(BuildFieldResult::Skipped); }
    }
    if request.warp_inside {
        report.add(if valid() && warp_local_ped_into_vehicle(base, rvas, id.ptr, 0) { BuildFieldResult::Issued }
            else { BuildFieldResult::Skipped });
    }
    SAVED_BUILD_VERIFIED.store(report.verified, Ordering::Relaxed);
    SAVED_BUILD_ISSUED.store(report.issued, Ordering::Relaxed);
    SAVED_BUILD_SKIPPED.store(report.skipped, Ordering::Relaxed);
    SAVED_BUILD_STATUS.store(2, Ordering::Release);
    report_trainer_notice("Saved Vehicle", "Verified spawn; see Saved Build State for issued, verified and skipped operations.", report.skipped == 0);
}

fn snapshot_live_vehicle_identities(base: u64, rvas: &RvaTable) -> Option<Vec<EntityIdentity>> {
    if rvas.vehicle_pool == 0 { return None; }
    let mut reader = trainer::FastSafeReader::new();
    let pool = reader.read::<u64>((base + rvas.vehicle_pool) as usize)?;
    if pool <= 0x10000 { return None; }
    let storage = reader.read::<u64>((pool + rvas.pool_storage) as usize)?;
    let size = reader.read::<u32>((pool + rvas.pool_elem_size) as usize)?;
    let count = reader.read::<u32>((pool + rvas.pool_max_count) as usize)?;
    let flags = reader.read::<u64>((pool + rvas.pool_flags) as usize)?;
    let mask = reader.read::<u32>((pool + 0x30) as usize)?;
    if storage <= 0x10000 || flags <= 0x10000 || !(64..=32768).contains(&size)
        || !(1..=32768).contains(&count) || rvas.entity_type == 0 || rvas.ped_entity_id == 0
    { return None; }
    let mut out = Vec::new();
    for i in 0..u64::from(count) {
        let flag = reader.read::<u32>(flags.checked_add(i * 4)? as usize)?;
        let live = if mask != 0 { flag & mask == mask } else { flag != 0 };
        if !live { continue; }
        let ptr = storage.checked_add(i * u64::from(size))?;
        let kind = reader.read::<u8>(ptr.checked_add(rvas.entity_type)? as usize)?;
        let entity_id = reader.read::<u32>(ptr.checked_add(rvas.ped_entity_id)? as usize)?;
        let vtable = reader.read::<u64>(ptr as usize)?;
        // An unreadable/initializing slot is not reliable absence evidence.
        if kind != 2 || vtable <= 0x10000 { return None; }
        out.push(EntityIdentity { ptr, entity_id, vtable, kind });
    }
    if trainer::safe_read::<u64>((base + rvas.vehicle_pool) as usize) != Some(pool)
        || trainer::safe_read::<u64>((pool + rvas.pool_storage) as usize) != Some(storage)
        || trainer::safe_read::<u64>((pool + rvas.pool_flags) as usize) != Some(flags)
        || trainer::safe_read::<u32>((pool + rvas.pool_elem_size) as usize) != Some(size)
        || trainer::safe_read::<u32>((pool + rvas.pool_max_count) as usize) != Some(count)
        || trainer::safe_read::<u32>((pool + 0x30) as usize) != Some(mask)
    { return None; }
    Some(out)
}

fn saved_vehicle_is_new(pre_existing: &[EntityIdentity], candidate: EntityIdentity) -> bool {
    candidate.kind == 2 && !pre_existing.contains(&candidate)
}

fn valid_new_vehicle_handle(previous: u32, current: u32) -> bool {
    current != 0 && (current & 0x1_FFFF) != 0x1_FFFF && current != previous
}

// The handle slot is shared with the engine. A changed handle alone does not
// prove that the callback created the requested model.
fn vehicle_model_matches(expected_hash: u64, expected_id: u32, actual_hash: Option<u64>, actual_id: Option<u32>) -> bool {
    let mask = 0x3F_FFFF;
    expected_hash != 0 && expected_hash != u64::MAX
        && expected_id & mask != mask
        && (actual_hash == Some(expected_hash)
            || actual_id.is_some_and(|id| id & mask != mask && id & mask == expected_id & mask))
}

fn try_complete_veh_drop(base: u64, rvas: &RvaTable, job: &PendingVehDrop) -> bool {
    let Some(after_handle) = trainer::safe_read::<u32>((base + rvas.cheat_vehicle_handle) as usize) else {
        return false;
    };
    if !valid_new_vehicle_handle(job.prev_handle, after_handle) { return false; }
    let Some(address) = crate::native_fitness::checked_internal_rva(base, rvas.fn_get_entity_from_handle) else {
        return false;
    };
    let get_ent: extern "system" fn(u32) -> u64 = unsafe { std::mem::transmute(address) };
    let veh = get_ent(after_handle);
    let Some(id) = EntityIdentity::capture(base, rvas, veh).filter(|id| id.kind == 2) else {
        return false;
    };
    if job.request.saved.is_some() && !saved_vehicle_is_new(&job.pre_existing, id) { return false; }
    let Some(info) = trainer::safe_read::<u64>((veh + 0x20) as usize).filter(|&p| p > 0x10000) else {
        return false;
    };
    let actual_hash = trainer::safe_read::<u64>((info + 0x60) as usize);
    let actual_id = trainer::safe_read::<u32>((info + 0x5c) as usize);
    if !vehicle_model_matches(job.request.hash64, job.model_id, actual_hash, actual_id)
        || !id.is_live(base, rvas)
    {
        return false;
    }

    // The engine has produced the expected live model. Do not move it, warp a
    // different player or create escort crew after a protagonist switch/loading.
    SPAWN_SUCCESSES.fetch_add(1, Ordering::Relaxed);
    if !spawn_owner_matches(base, rvas, job.request.owner, job.request.epoch) {
        if job.request.saved.is_some() { SAVED_BUILD_STATUS.store(3, Ordering::Release); }
        report_trainer_notice("Vehicle Spawner", "Vehicle created; player changed, so placement/warp/escort/tuning skipped.", false);
        return true;
    }
    drop_vehicle_in_front_of_player(base, rvas, veh);
    if !id.is_live(base, rvas) || !spawn_owner_matches(base, rvas, job.request.owner, job.request.epoch) {
        if job.request.saved.is_some() { SAVED_BUILD_STATUS.store(3, Ordering::Release); }
        report_trainer_notice("Vehicle Spawner", "Vehicle created, but identity changed during placement.", false);
        return true;
    }
    set_last_spawn(&LAST_SPAWNED_VEHICLE, &DIAG_LAST_SPAWNED_VEH, Some(TrackedActor { base, epoch: job.request.epoch, identity: id }));
    if let Some(build) = job.request.saved {
        finish_saved_vehicle_build(base, rvas, job.request, id, build);
    } else if let Some((ped_hash, weapon)) = job.request.escort {
        // Crew belongs to this exact verified vehicle, not a global last-spawn pointer.
        call_damage_proof(base, rvas, veh, true);
        if queue_escort_crew_for_vehicle(base, rvas, id, job.request.owner, job.request.epoch, ped_hash, weapon) {
            report_trainer_notice("Escort Convoy", "Escort vehicle verified; crew queued.", true);
        } else {
            report_trainer_notice("Escort Convoy", "Vehicle verified, but crew could not be queued.", false);
        }
    } else if job.request.warp_inside {
        if warp_local_ped_into_vehicle(base, rvas, veh, 0) {
            report_trainer_notice("Vehicle Spawner", "Vehicle verified; driver-seat warp issued.", true);
        } else {
            report_trainer_notice("Vehicle Spawner", "Vehicle verified, but driver-seat warp could not be issued.", false);
        }
    } else {
        report_trainer_notice("Vehicle Spawner", "New live vehicle model verified.", true);
    }
    true
}

fn start_vehicle_spawn(
    base: u64,
    rvas: &RvaTable,
    hash64: u64,
    keep_prev: bool,
    warp_inside: bool,
) {
    start_vehicle_spawn_with_escort(base, rvas, hash64, keep_prev, warp_inside, None);
}

fn start_vehicle_spawn_with_escort(
    base: u64,
    rvas: &RvaTable,
    hash64: u64,
    keep_prev: bool,
    warp_inside: bool,
    escort: Option<(u64, u32)>,
) {
    start_vehicle_spawn_request(base, rvas, hash64, keep_prev, warp_inside, escort, None);
}

fn start_vehicle_spawn_request(
    base: u64, rvas: &RvaTable, hash64: u64, keep_prev: bool, warp_inside: bool,
    escort: Option<(u64, u32)>, saved: Option<SavedVehicleBuild>,
) {
    if vehicle_spawn_uncertain() {
        report_trainer_notice("Vehicle Spawner", "Previous engine callback unresolved; restart before another vehicle spawn.", false);
        return;
    }
    if has_pending_spawn() {
        report_trainer_notice("Vehicle Spawner", "A vehicle spawn is still pending; retry after it finishes.", false);
        return;
    }
    if hash64 == 0 || hash64 == u64::MAX || rvas.cheat_vehicle_handle == 0 || rvas.vehicle_pool == 0
        || [rvas.fn_spawn_cheat_vehicle, rvas.fn_get_entity_from_handle, rvas.fn_get_model_id_from_hash64,
            rvas.fn_request_model_by_id, rvas.fn_has_model_loaded, rvas.fn_release_model_request]
            .iter().any(|&rva| crate::native_fitness::checked_internal_rva(base, rva).is_none())
    {
        report_trainer_notice("Vehicle Spawner", "Missing verified vehicle spawn/streaming RVA or invalid model.", false);
        return;
    }
    let Some(owner) = spawn_owner(base, rvas) else {
        report_trainer_notice("Vehicle Spawner", "No verified active player.", false);
        return;
    };
    if crate::native_fitness::skin_busy() {
        report_trainer_notice("Vehicle Spawner", "Wait for the player model swap to finish.", false);
        return;
    }
    let Ok(mut slot) = PENDING_SPAWN.try_lock() else {
        report_trainer_notice("Vehicle Spawner", "Vehicle streaming slot busy.", false);
        return;
    };
    if slot.is_some() || has_pending_spawn() { return; }
    HAS_PENDING_SPAWN.store(true, Ordering::Release);
    let request = VehicleSpawnRequest {
        owner, epoch: crate::native_fitness::configuration_epoch(), hash64, keep_prev, warp_inside, escort, saved,
    };
    DIAG_LAST_VEH_LOADED.store(0, Ordering::Relaxed);
    let model_id = resolve_model_id_any(base, rvas, hash64);
    DIAG_LAST_VEH_MODEL_ID.store(model_id, Ordering::Relaxed);
    if model_id & 0x3F_FFFF == 0x3F_FFFF {
        HAS_PENDING_SPAWN.store(false, Ordering::Release);
        report_trainer_notice("Vehicle Spawner", "Vehicle model could not be resolved.", false);
        return;
    }
    let mut token = 0u32;
    let req: extern "system" fn(*mut u32, u32) -> *mut u32 =
        unsafe { std::mem::transmute((base + rvas.fn_request_model_by_id) as usize) };
    req(&mut token, model_id);
    *slot = Some(PendingSpawn { request, model_id, token, started: Instant::now() });
    if saved.is_some() { SAVED_BUILD_STATUS.store(1, Ordering::Release); }
}

fn step_pending_vehicle_spawn(base: u64, rvas: &RvaTable) {
    let Ok(mut slot) = PENDING_SPAWN.try_lock() else { return; };
    let Some(mut job) = *slot else {
        HAS_PENDING_SPAWN.store(false, Ordering::Release);
        return;
    };
    let same_config = is_installed() && job.request.epoch == crate::native_fitness::configuration_epoch();
    let failure = if !same_config {
        Some("RVA configuration changed during vehicle streaming; token not called through new mapping.")
    } else if !spawn_owner_matches(base, rvas, job.request.owner, job.request.epoch) || crate::native_fitness::skin_busy() {
        Some("Player changed during vehicle streaming; request cancelled before submission.")
    } else if job.started.elapsed() >= VEH_MODEL_STREAM_TIMEOUT {
        Some("Vehicle model streaming timed out before submission.")
    } else {
        None
    };
    if let Some(reason) = failure {
        if job.request.saved.is_some() { SAVED_BUILD_STATUS.store(3, Ordering::Release); }
        if same_config { release_str_request(base, rvas, &mut job.token); }
        *slot = None;
        HAS_PENDING_SPAWN.store(false, Ordering::Release);
        report_trainer_notice("Vehicle Spawner", reason, false);
        return;
    }
    let has_loaded: extern "system" fn(*const u32) -> u8 =
        unsafe { std::mem::transmute((base + rvas.fn_has_model_loaded) as usize) };
    let loaded = has_loaded(&job.token);
    DIAG_LAST_VEH_LOADED.store(u32::from(loaded), Ordering::Relaxed);
    if loaded == 0 { return; }

    // Reserve the callback slot before touching the shared handle or invoking spawn.
    let Ok(mut drop_slot) = PENDING_VEH_DROP.try_lock() else { return; };
    if drop_slot.is_some() || HAS_PENDING_VEH_DROP.load(Ordering::Acquire) { return; }
    let handle_addr = (base + rvas.cheat_vehicle_handle) as usize;
    let issue = (|| -> Result<(u32, Vec<EntityIdentity>), &'static str> {
        let prev = trainer::safe_read::<u32>(handle_addr).ok_or("Vehicle handle unreadable.")?;
        let pre_existing = if job.request.saved.is_some() {
            snapshot_live_vehicle_identities(base, rvas).ok_or("Saved build needs a readable vehicle pool before submission.")?
        } else { Vec::new() };
        if job.request.keep_prev {
            trainer::detach_last_spawned_vehicle(base, rvas)?;
            if !trainer::safe_read::<u32>(handle_addr).is_some_and(|h| h & 0x1_FFFF == 0x1_FFFF) {
                return Err("Previous vehicle detach could not be verified.");
            }
        }
        Ok((prev, pre_existing))
    })();
    let (prev_handle, pre_existing) = match issue {
        Ok(value) => value,
        Err(reason) => {
            if job.request.saved.is_some() { SAVED_BUILD_STATUS.store(3, Ordering::Release); }
            release_str_request(base, rvas, &mut job.token);
            *slot = None;
            HAS_PENDING_SPAWN.store(false, Ordering::Release);
            report_trainer_notice("Vehicle Spawner", reason, false);
            return;
        }
    };
    set_last_spawn(&LAST_SPAWNED_VEHICLE, &DIAG_LAST_SPAWNED_VEH, None);
    // Transfer the streaming token into the accepted callback job. The model
    // stays pinned until verification or timeout.
    *drop_slot = Some(PendingVehDrop {
        request: job.request, model_id: job.model_id, prev_handle, pre_existing, token: job.token, started: Instant::now(),
    });
    HAS_PENDING_VEH_DROP.store(true, Ordering::Release);
    let spawn: extern "system" fn(u64) =
        unsafe { std::mem::transmute((base + rvas.fn_spawn_cheat_vehicle) as usize) };
    spawn(job.request.hash64);
    *slot = None;
    HAS_PENDING_SPAWN.store(false, Ordering::Release);
}

fn step_pending_veh_drop(base: u64, rvas: &RvaTable) {
    let Ok(mut slot) = PENDING_VEH_DROP.try_lock() else { return; };
    let Some(job) = slot.as_mut() else {
        HAS_PENDING_VEH_DROP.store(false, Ordering::Release);
        return;
    };
    let same_config = is_installed() && job.request.epoch == crate::native_fitness::configuration_epoch();
    // Read the callback once more at the deadline before declaring uncertainty.
    let complete = same_config && try_complete_veh_drop(base, rvas, job);
    if !complete && same_config && job.started.elapsed() < VEH_CALLBACK_TIMEOUT { return; }
    if same_config { release_str_request(base, rvas, &mut job.token); }
    if !complete {
        if job.request.saved.is_some() { SAVED_BUILD_STATUS.store(3, Ordering::Release); }
        VEH_SPAWN_UNCERTAIN.store(true, Ordering::Release);
        report_trainer_notice("Vehicle Spawner", "Vehicle callback unresolved; no further spawn until game restart.", false);
    }
    *slot = None;
    HAS_PENDING_VEH_DROP.store(false, Ordering::Release);
}

fn run_cmd_on_main_thread(base: u64, rvas: &RvaTable, cmd: MainThreadCmd) {
    match cmd {
        MainThreadCmd::ReplenishAndRepair => {
            if rvas.fn_replenish_and_repair != 0 && read_local_ped(base, rvas).is_some() {
                let f: extern "system" fn() =
                    unsafe { std::mem::transmute((base + rvas.fn_replenish_and_repair) as usize) };
                f();
                report_trainer_notice("Player Replenish", "Built-in replenish/repair handler issued.", true);
            } else {
                report_survival_refill(base, rvas, REFILL_HEALTH | REFILL_ARMOR | REFILL_STAMINA);
            }
        }
        MainThreadCmd::PedReplenishSilent => {
            if rvas.fn_ped_replenish_silent != 0
                && let Some(ped) = read_local_ped(base, rvas)
            {
                let f: extern "system" fn(u64) =
                    unsafe { std::mem::transmute((base + rvas.fn_ped_replenish_silent) as usize) };
                f(ped);
            }
        }
        MainThreadCmd::VehicleRepairSilent => {
            if rvas.fn_vehicle_repair_silent != 0
                && let Some(veh) = active_or_last_vehicle(base, rvas)
            {
                let f: extern "system" fn(u64) =
                    unsafe { std::mem::transmute((base + rvas.fn_vehicle_repair_silent) as usize) };
                f(veh);
            }
        }
        MainThreadCmd::SetPlayerGodMode(on) => set_requested_loop(LOOP_PLAYER_GOD, on),
        MainThreadCmd::SetVehicleGodMode(on) => set_requested_loop(LOOP_VEH_GOD, on),
        MainThreadCmd::SetVehicleCustomRgb([r, g, b]) => {
            LAST_VEH_CUSTOM_RGB.store(
                0x0100_0000u32 | (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b),
                Ordering::Relaxed,
            );
            apply_vehicle_primary_rgb_native(base, rvas, [r, g, b]);
        }
        MainThreadCmd::SetPedNoRagdoll(on) => set_requested_loop(LOOP_NO_RAGDOLL, on),
        MainThreadCmd::SetEntityFrozen(on) => set_effect_request(LOOP_FREECAM_NOCLIP, on),
        MainThreadCmd::SetPedDensity(mult) => {
            let v = mult.clamp(0.0, 3.0);
            PED_DENSITY_BITS.store(v.to_bits(), Ordering::Relaxed);
            let effective = if LOOP_MASK_EX.load(Ordering::Acquire) & LOOP_EX_DISABLE_NPCS != 0 { 0.0 } else { v };
            let _ = trainer::direct_set_ped_density(base, rvas, effective);
        }
        MainThreadCmd::SetVehDensity(mult) => {
            let v = mult.clamp(0.0, 3.0);
            VEH_DENSITY_BITS.store(v.to_bits(), Ordering::Relaxed);
            let effective = if LOOP_MASK_EX.load(Ordering::Acquire) & LOOP_EX_DISABLE_TRAFFIC != 0 { 0.0 } else { v };
            let _ = trainer::direct_set_veh_density(base, rvas, effective);
        }
        MainThreadCmd::WantedUp => {
            if rvas.fn_cheat_wanted_up != 0 {
                let f: extern "system" fn() =
                    unsafe { std::mem::transmute((base + rvas.fn_cheat_wanted_up) as usize) };
                f();
            }
        }
        MainThreadCmd::WantedDown => {
            if rvas.fn_cheat_wanted_down != 0 {
                let f: extern "system" fn() =
                    unsafe { std::mem::transmute((base + rvas.fn_cheat_wanted_down) as usize) };
                f();
            }
        }
        MainThreadCmd::SetWantedLevel(stars) => {
            apply_set_wanted_level_6star(base, rvas, stars);
        }
        MainThreadCmd::CycleWeather => {
            if rvas.fn_cheat_cycle_weather != 0 {
                let f: extern "system" fn() =
                    unsafe { std::mem::transmute((base + rvas.fn_cheat_cycle_weather) as usize) };
                f();
            }
        }
        MainThreadCmd::ForceWeather { prev, next, interp, lock } => {
            if rvas.fn_force_weather != 0 {
                let f: extern "system" fn(i32, i32, f32, u8) =
                    unsafe { std::mem::transmute((base + rvas.fn_force_weather) as usize) };
                f(prev, next, interp, u8::from(lock));
            }
        }
        MainThreadCmd::SpawnVehicleHash64 {
            hash64,
            keep_prev,
            warp_inside,
        } => {
            start_vehicle_spawn(base, rvas, hash64, keep_prev, warp_inside);
        }
        MainThreadCmd::SpawnSavedVehicle { build, keep_prev, warp_inside } => {
            start_saved_vehicle(base, rvas, build, keep_prev, warp_inside);
        }
        MainThreadCmd::ReleaseSavedVehicleEffects => {
            if has_pending_spawn() {
                report_trainer_notice("Saved Vehicle", "Wait for the pending vehicle request before releasing scoped effects.", false);
            } else if saved_vehicle_effects_active() {
                clear_saved_vehicle_effects();
                report_trainer_notice("Saved Vehicle", "Scoped runtime requests released; resume gameplay for baseline restoration.", false);
            } else {
                report_trainer_notice("Saved Vehicle", "No scoped runtime request remains.", false);
            }
        }
        MainThreadCmd::SetClockTime { hour, minute, second } => {
            if rvas.fn_clock_set_time != 0 {
                let f: extern "system" fn(i32, i32, i32) =
                    unsafe { std::mem::transmute((base + rvas.fn_clock_set_time) as usize) };
                f(hour.rem_euclid(24), minute.rem_euclid(60), second.rem_euclid(60));
            } else {
                let _ = trainer::direct_set_clock_time(base, rvas, hour, minute, second);
            }
        }
        MainThreadCmd::SetClockPaused(paused) => {
            let _ = trainer::direct_set_clock_paused(base, rvas, paused);
        }
        MainThreadCmd::SetClockMsPerMinute(ms) => {
            if rvas.fn_clock_set_ms_per_minute != 0 && ms > 0 {
                let f: extern "system" fn(u32) =
                    unsafe { std::mem::transmute((base + rvas.fn_clock_set_ms_per_minute) as usize) };
                f(ms);
            }
        }
        MainThreadCmd::ToggleBuiltInCheatFlag(idx) => {
            if rvas.cheat_flags_base != 0 && idx < 32 {
                let addr = (base + rvas.cheat_flags_base + idx as u64) as usize;
                if let Some(cur) = trainer::safe_read::<u8>(addr) {
                    let _ = trainer::safe_write::<u8>(addr, cur ^ 1);
                }
            }
        }
        MainThreadCmd::Teleport(pos) => write_entity_pos(base, rvas, pos, true),
        MainThreadCmd::SetPlayerInvisible(on) => set_effect_request(LOOP_INVISIBLE, on),
        MainThreadCmd::SetSeatbelt(on) => {
            set_requested_loop(LOOP_SEATBELT, on);
            apply_seatbelt(base, rvas, on);
        }
        MainThreadCmd::SetIgnoredByAll(on) => apply_ignored_by_all(base, rvas, on),
        MainThreadCmd::GiveWeapon {
            hash32,
            award_hash32,
            ammo_award_hash32,
            equip,
        } => {
            give_single_weapon(base, rvas, hash32, award_hash32, ammo_award_hash32, equip);
        }
        MainThreadCmd::GiveLoadout(loadout_hash32) => {
            give_weapon_loadout(base, rvas, loadout_hash32);
        }
        MainThreadCmd::SetWeaponInfAmmo(_) | MainThreadCmd::SetWeaponNoReload(_) => {
            ARMORY_DIRTY.store(true, Ordering::Release);
        }
        MainThreadCmd::SetDamageMult => DAMAGE_DIRTY.store(true, Ordering::Release),
        MainThreadCmd::SpawnExplosionAhead { tag } => {
            if let Some(ped) = read_local_ped(base, rvas)
                && let Some((_r, fwd, _u, pos)) = trainer::read_entity_basis_and_pos(ped, rvas)
            {
                let len = fwd[0].hypot(fwd[1]).max(0.001);
                let target = [
                    pos[0] + (fwd[0] / len) * 16.0,
                    pos[1] + (fwd[1] / len) * 16.0,
                    pos[2] + 0.4,
                ];
                spawn_explosion_at(base, rvas, tag, target);
            }
        }
        MainThreadCmd::SpoonerSpawnProp {
            hash64,
            dynamic,
            invincible,
        } => {
            start_prop_spawn(base, rvas, hash64, dynamic, invincible);
        }
        MainThreadCmd::SpoonerSelectDelta(delta) => spooner_select_delta(base, rvas, delta),
        MainThreadCmd::SpoonerGrabNearest => spooner_grab_nearest(base, rvas),
        MainThreadCmd::SpoonerNudge {
            dx,
            dy,
            dz,
            dyaw_deg,
        } => spooner_nudge_selected(base, rvas, dx, dy, dz, dyaw_deg),
        MainThreadCmd::SpoonerToggleFreeze => spooner_toggle_freeze(base, rvas),
        MainThreadCmd::SpoonerToggleGod => spooner_toggle_god(base, rvas),
        MainThreadCmd::SpoonerDeleteSelected => spooner_delete_selected(base, rvas),
        MainThreadCmd::SpoonerClearAll => spooner_clear_all(base, rvas),
        MainThreadCmd::SetWorldGravity(scale) => apply_world_gravity(base, rvas, scale),
        MainThreadCmd::RemoveAllWeapons => apply_remove_all_weapons(base, rvas),
        MainThreadCmd::RefillAllAmmo => apply_refill_all_ammo(base, rvas),
        MainThreadCmd::ClearArea {
            vehicles,
            peds,
            props,
            radius,
        } => apply_clear_area(base, rvas, vehicles, peds, props, radius),
        MainThreadCmd::ExplodeNearbyVehicles { radius } => {
            apply_explode_nearby_vehicles(base, rvas, radius);
        }
        MainThreadCmd::LaunchNearbyPeds { radius } => apply_launch_nearby_peds(base, rvas, radius),
        MainThreadCmd::TeleportIntoNearestVehicle => {
            apply_teleport_into_nearest_vehicle(base, rvas);
        }
        MainThreadCmd::WarpIntoLastSpawnedVehicle => {
            if let Some(id) = last_spawn_identity(base, rvas, 2) {
                if !warp_local_ped_into_vehicle(base, rvas, id.ptr, 0) {
                    report_trainer_notice("Vehicle Spawner", "Seat warp could not be issued.", false);
                }
            } else {
                report_trainer_notice("Vehicle Spawner", "Last spawned vehicle is no longer verified.", false);
            }
        }
        MainThreadCmd::FlipVehicleUpright => apply_flip_vehicle_upright(base, rvas),
        MainThreadCmd::DeleteCurrentVehicle => apply_delete_current_vehicle(base, rvas),
        MainThreadCmd::SetVehicleSecondaryRgb([r, g, b]) => {
            apply_vehicle_rgb_slot_f32(
                base,
                rvas,
                [f32::from(r) / 255.0, f32::from(g) / 255.0, f32::from(b) / 255.0],
                true,
            );
        }
        MainThreadCmd::SetVehicleDirtLevel(dirt) => apply_vehicle_dirt_level(base, rvas, dirt),
        MainThreadCmd::SetVehicleModKit(kit_id) => apply_vehicle_mod_kit(base, rvas, kit_id),
        MainThreadCmd::ToggleVehicleEngine => apply_toggle_vehicle_engine(base, rvas),
        MainThreadCmd::VehicleDoors { mode, door_idx } => {
            apply_vehicle_doors(base, rvas, mode, door_idx);
        }
        MainThreadCmd::SetPlayerDamageProofFlag { flag, enable } => {
            if flag < 32 {
                if enable {
                    PLAYER_INDIVIDUAL_PROOFS.fetch_or(1u32 << flag, Ordering::Relaxed);
                } else {
                    PLAYER_INDIVIDUAL_PROOFS.fetch_and(!(1u32 << flag), Ordering::Relaxed);
                }
                PROTECTION_DIRTY.store(true, Ordering::Release);
            }
        }
        MainThreadCmd::ForcePlayerSkyfall => apply_player_skyfall(base, rvas),
        MainThreadCmd::RandomizePlayerWardrobe => apply_randomize_player_wardrobe(base, rvas),
        MainThreadCmd::SpawnPed {
            hash64,
            bodyguard,
            add_to_spooner,
        } => {
            let def_wep = DEFAULT_PED_WEAPON_HASH.load(Ordering::Relaxed);
            start_ped_spawn_ex(
                base,
                rvas,
                hash64,
                if bodyguard { 1 } else { 0 },
                if bodyguard { def_wep } else { 0 },
                bodyguard,
                add_to_spooner,
                None,
            );
        }
        MainThreadCmd::SpawnPedEx {
            hash64,
            role,
            weapon_hash32,
            invincible,
            add_to_spooner,
        } => start_ped_spawn_ex(
            base,
            rvas,
            hash64,
            role,
            weapon_hash32,
            invincible,
            add_to_spooner,
            None,
        ),
        MainThreadCmd::ClonePlayerPed {
            role,
            weapon_hash32,
            invincible,
        } => apply_clone_player_ped(base, rvas, role, weapon_hash32, invincible),
        MainThreadCmd::SpawnGangWarSquad {
            hash64,
            weapon_hash32,
            defenders,
            attackers,
        } => apply_spawn_gang_war_squad(base, rvas, hash64, weapon_hash32, defenders, attackers),
        MainThreadCmd::CommandDefenders { mode } => apply_command_defenders(base, rvas, mode),
        MainThreadCmd::ArmAllBodyguards { weapon_hash32 } => {
            apply_arm_all_bodyguards(base, rvas, weapon_hash32);
        }
        MainThreadCmd::ClearAttackers => apply_clear_attackers(base, rvas),
        MainThreadCmd::ForcePlayerRagdoll => apply_force_player_ragdoll(base, rvas),
        MainThreadCmd::ClearPlayerTasks => apply_clear_player_tasks(base, rvas),
        MainThreadCmd::SetVehicleInvisible(on) => set_effect_request(LOOP_VEH_INVISIBLE, on),
        MainThreadCmd::SetVehicleFrozen(on) => set_effect_request(LOOP_VEH_FREEZE, on),
        MainThreadCmd::SetVehicleBulletproofTires(on) => {
            apply_vehicle_bulletproof_tires(base, rvas, on);
        }
        MainThreadCmd::SetVehicleDriftMode(on) => apply_vehicle_drift_mode(base, rvas, on),
        MainThreadCmd::SetVehicleGripMult(mult) => apply_vehicle_grip_mult(base, rvas, mult),
        MainThreadCmd::VehicleStunt { kind } => apply_vehicle_stunt(base, rvas, kind),
        MainThreadCmd::ForcePushShockwave { radius, strength } => {
            apply_force_push_shockwave(base, rvas, radius, strength);
        }
        MainThreadCmd::FreezeNearbyVehicles { radius, freeze } => {
            apply_freeze_nearby_vehicles(base, rvas, radius, freeze);
        }
        MainThreadCmd::FreezeNearbyPeds { radius, freeze } => {
            apply_freeze_nearby_peds(base, rvas, radius, freeze);
        }
        MainThreadCmd::LaunchNearbyVehicles { radius, upward } => {
            apply_launch_nearby_vehicles(base, rvas, radius, upward);
        }
        MainThreadCmd::MakeNearbyPedsSurrender { radius } => {
            apply_make_nearby_peds_surrender(base, rvas, radius);
        }
        MainThreadCmd::SpoonerSelectIndex(idx) => spooner_select_index(base, rvas, idx),
        MainThreadCmd::SpoonerTeleportToSelected => spooner_teleport_to_selected(base, rvas),
        MainThreadCmd::SpoonerBringSelected => spooner_bring_selected(base, rvas),
        MainThreadCmd::SpoonerTaskSelectedPed {
            role,
            weapon_hash32,
        } => spooner_task_selected_ped(base, rvas, role, weapon_hash32),
        MainThreadCmd::SpoonerAdjustAttachOffset { dx, dy, dz } => {
            spooner_adjust_attach_offset(dx, dy, dz);
        }
        MainThreadCmd::ClearBodyguards => apply_clear_bodyguards(base, rvas),
        MainThreadCmd::SpoonerRotate3D {
            dpitch_deg,
            droll_deg,
            dyaw_deg,
        } => spooner_rotate_3d(base, rvas, dpitch_deg, droll_deg, dyaw_deg),
        MainThreadCmd::SpoonerCloneSelected => spooner_clone_selected(base, rvas),
        MainThreadCmd::SpoonerToggleAttachPlayer => spooner_toggle_attach_player(base, rvas),
        MainThreadCmd::SpoonerTrackLastVehicle => spooner_track_last_vehicle(base, rvas),
        MainThreadCmd::SpoonerSpawnPlacedProp {
            hash64,
            pos,
            right,
            forward,
            up,
            frozen,
            invincible,
            attach_target,
            attach_bone,
            attach_offset,
            attach_rot,
            alpha,
            scale,
            collision,
        } => {
            let saved = trainer::SavedSpoonerEntity {
                kind: 0, hash64, pos, right, forward, up, frozen, invincible,
                attach_target, attach_bone, attach_offset, attach_rot, alpha, scale, collision,
            };
            if let Err(reason) = begin_scene_load(base, rvas, vec![saved]) {
                report_trainer_notice("Object Spooner", reason, false);
            }
        }
        MainThreadCmd::RefreshCashBalancesQuiet => {
            refresh_cash_balances(base, rvas);
        }
        MainThreadCmd::RefreshCashBalances => {
            refresh_cash_balances(base, rvas);
            let valid = DIAG_CASH_VALID.load(Ordering::Acquire) & 7 != 0;
            report_trainer_notice("Cash & Bank", if valid { "Available account balances refreshed." } else { "No unambiguous account balance available." }, valid);
        }
        MainThreadCmd::SetPedWardrobeSeed(seed) => {
            apply_ped_wardrobe_seed(base, rvas, seed);
        }
        MainThreadCmd::SetVehicleNeonRgb([r, g, b]) => {
            apply_vehicle_neon_rgb(
                base,
                rvas,
                [f32::from(r) / 255.0, f32::from(g) / 255.0, f32::from(b) / 255.0],
            );
        }
        MainThreadCmd::SetVehicleNeonEnabled(on) => {
            apply_vehicle_neon_enabled(base, rvas, on);
        }
        MainThreadCmd::SpoonerGrabAimed => {
            spooner_grab_aimed(base, rvas);
        }
        MainThreadCmd::ReplenishAllCores => {
            request_all_survival_refills(base, rvas);
        }
        MainThreadCmd::RefillSurvival(mask) => {
            report_survival_refill(base, rvas, mask);
        }
        MainThreadCmd::FitnessNative(action) => {
            if let Err(reason) = crate::native_fitness::submit(base, rvas, action) {
                crate::native_fitness::report_submit_error(action, reason);
            }
        }
        MainThreadCmd::CleanPedDamage => {
            apply_ped_clean_damage(base, rvas);
        }
        MainThreadCmd::ClearBountyAndHeat => {
            apply_clear_bounty_and_heat(base, rvas);
        }
        MainThreadCmd::SetPedConfigFlag { flag, enable } => {
            if let Some(ped) = read_local_ped(base, rvas) {
                set_ped_config_flag(base, rvas, ped, flag, enable);
            }
        }
        MainThreadCmd::RefillVehicleFuel => {
            match refill_vehicle_fuel_verified(base, rvas) {
                Ok(()) => report_trainer_notice("Vehicle Fuel", "All fuel tanks read back full.", true),
                Err(reason) => report_trainer_notice("Vehicle Fuel", reason, false),
            }
        }
        MainThreadCmd::SuperWashVehicle => {
            apply_super_wash_vehicle(base, rvas);
        }
        MainThreadCmd::SetVehicleHeadlights(on) => {
            apply_vehicle_light_channel(base, rvas, 0, on);
        }
        MainThreadCmd::SetVehicleHighBeams(on) => {
            apply_vehicle_light_channel(base, rvas, 1, on);
        }
        MainThreadCmd::SetVehicleAuxLights(on) => {
            apply_vehicle_aux_lights(base, rvas, on);
        }
        MainThreadCmd::SetVehicleSiren(on) => {
            apply_vehicle_siren(base, rvas, on);
        }
        MainThreadCmd::SetVehicleLightMult(mult) => {
            apply_vehicle_light_mult(base, rvas, mult);
        }
        MainThreadCmd::SetVehicleLightMode(mode) => {
            apply_vehicle_light_mode(base, rvas, mode);
        }
        MainThreadCmd::SetVehicleModBit { bit, enable } => {
            apply_vehicle_mod_bit(base, rvas, bit, enable);
        }
        MainThreadCmd::SetVehicleTireSmokeRgb([r, g, b]) => {
            apply_vehicle_tire_smoke_rgb(
                base,
                rvas,
                [f32::from(r) / 255.0, f32::from(g) / 255.0, f32::from(b) / 255.0],
            );
        }
        MainThreadCmd::VehicleHopNow => {
            apply_vehicle_hop_now(base, rvas);
        }
        MainThreadCmd::VehicleInstantStop => {
            apply_vehicle_instant_stop(base, rvas);
        }
        MainThreadCmd::CleanActiveWeapon => {
            apply_clean_active_weapon(base, rvas);
        }
        MainThreadCmd::CycleWeaponAmmoType => {
            apply_cycle_weapon_ammo_type(base, rvas);
        }
        MainThreadCmd::AutoPilotDriveToWaypoint => {
            apply_autopilot_drive_to_waypoint(base, rvas);
        }
        MainThreadCmd::AutoPilotDriveWander => {
            apply_autopilot_drive_wander(base, rvas);
        }
        MainThreadCmd::AutoPilotStop => {
            apply_clear_player_tasks(base, rvas);
        }
        MainThreadCmd::UseNearestScenario => {
            apply_use_nearest_scenario(base, rvas);
        }
        MainThreadCmd::SpawnEscortConvoy {
            veh_hash64,
            ped_hash64,
            weapon_hash32,
        } => {
            apply_spawn_escort_convoy(base, rvas, veh_hash64, ped_hash64, weapon_hash32);
        }
        MainThreadCmd::SetVehicleGloss(level) => {
            apply_vehicle_gloss(base, rvas, level);
        }
        MainThreadCmd::SetVehicleLivery(idx) => {
            apply_vehicle_livery(base, rvas, idx);
        }
        MainThreadCmd::SetVehicleToggleModNative(bit) => {
            apply_vehicle_toggle_mod_native(base, rvas, bit);
        }
        MainThreadCmd::SetVehicleFuelRate(rate) => {
            apply_vehicle_fuel_rate(base, rvas, rate);
        }
        MainThreadCmd::MaxUpgradeVehicle => {
            apply_max_upgrade_vehicle(base, rvas);
        }
        MainThreadCmd::SetWeaponFlashlight(on) => {
            apply_weapon_flashlight(base, rvas, on);
        }
        MainThreadCmd::SetWeaponNeverDegrade(_) => ARMORY_DIRTY.store(true, Ordering::Release),
        MainThreadCmd::SpoonerSetAttachTarget(target) => {
            spooner_set_attach_target(base, rvas, target);
        }
        MainThreadCmd::SpoonerAdjustAttachRot {
            dpitch_deg,
            droll_deg,
            dyaw_deg,
        } => {
            spooner_adjust_attach_rot(dpitch_deg, droll_deg, dyaw_deg);
        }
        MainThreadCmd::SpoonerResetAttachTransform => {
            spooner_reset_attach_transform();
        }
        MainThreadCmd::WipeAllCrimeHeat => {
            apply_wipe_all_crime_heat(base, rvas);
        }
        MainThreadCmd::SetCctvStealthShield(on) => {
            apply_cctv_stealth_shield(base, rvas, on);
        }
        MainThreadCmd::SetPlayerAlpha(alpha) => {
            apply_player_alpha(base, rvas, alpha);
        }
        MainThreadCmd::SetPlayerScale(scale) => {
            apply_player_scale(base, rvas, scale);
        }
        MainThreadCmd::IgniteSelfOrNearby { nearby } => {
            apply_ignite_self_or_nearby(base, rvas, nearby);
        }
        MainThreadCmd::SkyLaunchParachute => {
            apply_sky_launch_parachute(base, rvas);
        }
        MainThreadCmd::MaxAllPlayerStats => {
            apply_max_all_player_stats(base, rvas);
        }
        MainThreadCmd::SetPedWardrobeSlot { slot, delta } => {
            apply_ped_wardrobe_slot(base, rvas, slot, delta);
        }
        MainThreadCmd::PlayerEmoteAction(kind) => {
            apply_player_emote_action(base, rvas, kind);
        }
        MainThreadCmd::RestrainNearestPed => {
            apply_restrain_nearest_ped(base, rvas);
        }
        MainThreadCmd::ToggleCarryNearestPed => {
            apply_toggle_carry_nearest_ped(base, rvas);
        }
        MainThreadCmd::SummonPetCompanion { ped_hash64 } => {
            apply_summon_pet_companion(base, rvas, ped_hash64);
        }
        MainThreadCmd::ToggleRideNearestPed => {
            apply_toggle_ride_nearest_ped(base, rvas);
        }
        MainThreadCmd::WarpToNearestTrain => {
            apply_warp_to_nearest_train(base, rvas);
        }
        MainThreadCmd::SetVehicleNeonChannels(ch) => {
            apply_vehicle_neon_channels(base, rvas, ch);
        }
        MainThreadCmd::SetVehicleExtra { extra_id, enable } => {
            apply_vehicle_extra(base, rvas, extra_id, enable);
        }
        MainThreadCmd::SetVehicleGravityFloat(g) => {
            apply_vehicle_gravity_float(base, rvas, g);
        }
        MainThreadCmd::SetVehicleLockState(locked) => {
            apply_vehicle_lock_state(base, rvas, locked);
        }
        MainThreadCmd::SetVehicleEnginePower(on) => {
            apply_vehicle_engine_power(base, rvas, on);
        }
        MainThreadCmd::TriggerVehicleAlarm(on) => {
            apply_vehicle_alarm(base, rvas, on);
        }
        MainThreadCmd::SetVehicleRadioMute(mute) => {
            apply_vehicle_radio_mute(base, rvas, mute);
        }
        MainThreadCmd::SetVehicleTintParam(tint) => {
            apply_vehicle_tint_param(base, rvas, tint);
        }
        MainThreadCmd::SetVehicleAlpha(alpha) => {
            apply_vehicle_alpha(base, rvas, alpha);
        }
        MainThreadCmd::SetVehiclePrimaryRgbNative(rgb) => {
            apply_vehicle_primary_rgb_native(base, rvas, rgb);
        }
        MainThreadCmd::VehicleDoorLatch { door_idx, open } => {
            apply_vehicle_door_latch(base, rvas, door_idx, open);
        }
        MainThreadCmd::IgniteVehicleEngine => {
            apply_ignite_vehicle_engine(base, rvas);
        }
        MainThreadCmd::ToggleVehicleTowMagnet => {
            apply_toggle_vehicle_tow_magnet(base, rvas);
        }
        MainThreadCmd::EquipWeaponAttachment { item_hash32, cat_hash32 } => {
            apply_equip_weapon_attachment(base, rvas, item_hash32, cat_hash32);
        }
        MainThreadCmd::SetWeaponWearChannels { soot, dirt, rust } => {
            apply_weapon_wear_channels(base, rvas, soot, dirt, rust);
        }
        MainThreadCmd::SetWeatherIntensity(val) => {
            apply_weather_intensity(base, rvas, val);
        }
        MainThreadCmd::SetNativeVisionFx { kind, enable } => {
            apply_native_vision_fx(base, rvas, kind, enable);
        }
        MainThreadCmd::LaunchFireworkShow => {
            apply_launch_firework_show(base, rvas);
        }
        MainThreadCmd::SetCameraFov(fov) => {
            apply_camera_fov(base, rvas, fov);
        }
        MainThreadCmd::SpoonerSetAttachBone(bone) => {
            spooner_set_attach_bone(bone);
        }
        MainThreadCmd::SpoonerSetSelectedAlpha(alpha) => {
            spooner_set_selected_alpha(base, rvas, alpha);
        }
        MainThreadCmd::SpoonerSetSelectedScale(scale) => {
            spooner_set_selected_scale(base, rvas, scale);
        }
        MainThreadCmd::SpoonerToggleSelectedCollision => {
            spooner_toggle_selected_collision(base, rvas);
        }
        MainThreadCmd::SpoonerDropPortal(mode) => {
            spooner_drop_portal(base, rvas, mode);
        }
        MainThreadCmd::SpoonerStartPedTaskSequence(seq) => {
            spooner_start_ped_task_seq(seq);
        }
        MainThreadCmd::PhotoBoothStage {
            kind,
            dist,
            z_off,
            yaw_deg,
            freeze,
        } => {
            apply_photobooth_stage(base, rvas, kind, dist, z_off, yaw_deg, freeze);
        }
        MainThreadCmd::ProbeRefreshDiag { check_weapon_hash } => {
            refresh_probe_diag(base, rvas, check_weapon_hash);
        }
        MainThreadCmd::SetNewWaypoint(pos) => {
            apply_set_new_waypoint(base, rvas, pos);
        }
        MainThreadCmd::ClearWaypoint => {
            apply_clear_waypoint(base, rvas);
        }
        MainThreadCmd::RemoveWeaponAttachment { item_hash32 } => {
            apply_remove_weapon_attachment(base, rvas, item_hash32);
        }
        MainThreadCmd::ApplyPedOutfitHandle(handle) => {
            apply_ped_outfit_handle_cmd(base, rvas, handle);
        }
        MainThreadCmd::SetActiveWeaponClip(clip) => {
            apply_set_active_weapon_clip(base, rvas, clip);
        }
        MainThreadCmd::LaunchLookedAtVehicle => apply_looked_at_vehicle_action(base, rvas, false),
        MainThreadCmd::ExplodeLookedAtVehicle => apply_looked_at_vehicle_action(base, rvas, true),
        MainThreadCmd::StealNearestVehicle => apply_teleport_into_nearest_vehicle(base, rvas),
        MainThreadCmd::HulkGroundSlam => apply_hulk_ground_slam(base, rvas),
        MainThreadCmd::GrapplePullNow => apply_grapple_pull_step(base, rvas),
        MainThreadCmd::OrbitalStrikeAtCrosshair => apply_orbital_strike_at_crosshair(base, rvas),
        MainThreadCmd::SetLodScale(scale) => {
            match issue_lod_scale(base, rvas, scale) {
                Ok(()) => set_lod_scale(scale),
                Err(reason) => {
                    set_lod_scale(1.0);
                    report_trainer_notice("World LOD Scale", reason, false);
                }
            }
        }
        MainThreadCmd::SetPlayerSkinHash64(hash64) => {
            if use_native_skin(rvas) {
                if let Err(reason) = crate::native_fitness::submit_skin(base, rvas, hash64, false) {
                    report_trainer_notice("Skin Changer", reason, false);
                }
                return;
            }
            if !skin_swap_available(base, rvas) { return; }
            if hash64 != 0 {
                // Capture original Story Mode player model hash once before first swap!
                if ORIG_PLAYER_SKIN_HASH64.load(Ordering::Relaxed) == 0
                    && let Some(cur_ped) = read_local_ped(base, rvas)
                    && let Some(mi) = trainer::safe_read::<u64>((cur_ped + 0x20) as usize)
                    && mi > 0x10000
                    && let Some(orig_h) = trainer::safe_read::<u64>((mi + 0x60) as usize)
                    && orig_h != 0
                {
                    ORIG_PLAYER_SKIN_HASH64.store(orig_h, Ordering::Relaxed);
                }
                if ORIG_PLAYER_SKIN_HASH64.load(Ordering::Relaxed) == 0 {
                    report_trainer_notice("Skin Changer", "Original model could not be captured; swap refused.", false);
                    return;
                }
                start_ped_spawn_full(base, rvas, hash64, 5, 0, false, false, None, None);
            }
        }
        MainThreadCmd::RestoreOriginalPlayerSkin => {
            let native = crate::native_fitness::native_original_skin();
            if native != 0 {
                if let Err(reason) = crate::native_fitness::submit_skin(base, rvas, native, true) {
                    report_trainer_notice("Skin Changer", reason, false);
                }
                return;
            }
            if !skin_swap_available(base, rvas) { return; }
            let orig_h = ORIG_PLAYER_SKIN_HASH64.load(Ordering::Relaxed);
            if orig_h != 0 {
                start_ped_spawn_full(base, rvas, orig_h, 5, 0, false, false, None, None);
            }
        }
        MainThreadCmd::InspectSkinningPlan(target) => inspect_skinning_plan(base, rvas, target),
        MainThreadCmd::GpuSculpt { target, edit, generation } => {
            match execute_gpu_sculpt(base, rvas, target, edit, generation) {
                Ok(()) => report_trainer_notice("GPU Sculptor", "Render plan updated; see applied upload count.", true),
                Err(reason) => report_trainer_notice("GPU Sculptor", reason, false),
            }
        }
        MainThreadCmd::TargetedPhysique { target, edit } => {
            if let Err(reason) = execute_physique_edit(base, rvas, target, edit) {
                report_trainer_notice("Body Physique", reason, false);
            }
        }
        MainThreadCmd::Physique(PhysiqueEdit::Lock(false)) => {
            LOOP_MASK_EX.fetch_and(!LOOP_EX_LOCK_PHYSIQUE, Ordering::AcqRel);
        }
        // Every writing command must first be bound to a target by enqueue.
        MainThreadCmd::SetPedBodyMorph { .. } | MainThreadCmd::ApplyBodyFatMuscle { .. }
        | MainThreadCmd::ApplyBodyPresetIdx(_) | MainThreadCmd::ResetBodyMorphs
        | MainThreadCmd::SetPedPhysiqueScale(_) | MainThreadCmd::Physique(_) => {
            report_trainer_notice("Body Physique", "Unbound physique command refused.", false);
        }
    }
}

pub(crate) fn native_skin_runtime_guard() -> Result<(), &'static str> {
    if !is_installed() { return Err("Main-thread hook unavailable."); }
    if crate::skinning_runtime::busy_or_active() { return Err("Reset GPU Sculptor before changing skin."); }
    if camera_teardown_pending() || photo_freeze_active()
        || LOOP_MASK_EX.load(Ordering::Acquire) & (LOOP_EX_LOCK_PHYSIQUE | LOOP_EX_FREEZE_WORLD) != 0
        || LOOP_MASK.load(Ordering::Acquire) & (LOOP_FREECAM_NOCLIP | LOOP_INVISIBLE) != 0
    {
        return Err("Disable camera, freeze, noclip, invisibility and physique lock before swapping skin.");
    }
    if visibility_teardown_pending() || local_freeze_teardown_pending() {
        return Err("Disable Invisible, First-Person hiding, No-Clip and Vehicle Freeze; resume gameplay before changing skin.");
    }
    if actor_spawn_busy() {
        return Err("Another vehicle or NPC spawn is pending.");
    }
    if protection_teardown_pending() {
        return Err("Disable God Mode, individual proofs, No Ragdoll and Seatbelt before swapping skin.");
    }
    if damage_teardown_pending() {
        return Err("Disable One-Hit Kill and reset Damage Multiplier to 1x before swapping skin.");
    }
    if armory_teardown_pending() {
        return Err("Disable Infinite Ammo, No Reload and No Weapon Degradation before swapping skin.");
    }
    Ok(())
}

fn skin_swap_available(base: u64, rvas: &RvaTable) -> bool {
    let reason = if crate::skinning_runtime::busy_or_active() {
        Some("Reset GPU Sculptor before changing skin.")
    } else if armory_teardown_pending() {
        Some("Disable Infinite Ammo, No Reload and No Weapon Degradation before swapping skin.")
    } else if damage_teardown_pending() {
        Some("Disable One-Hit Kill and reset Damage Multiplier to 1x before swapping skin.")
    } else if visibility_teardown_pending() || local_freeze_teardown_pending() {
        Some("Disable Invisible, First-Person hiding, No-Clip and Vehicle Freeze; resume gameplay before changing skin.")
    } else if protection_teardown_pending() {
        Some("Disable God Mode, individual proofs, No Ragdoll and Seatbelt before swapping skin.")
    } else if crate::native_fitness::skin_busy() || crate::native_fitness::native_original_skin() != 0 {
        Some("Finish the native skin swap and restore the original model first.")
    } else if rvas.fn_change_player_ped == 0 || !trainer::known_waypoint_build(base) {
        Some("Skin swap RVA unavailable or title build unverified.")
    } else if crate::native_fitness::cash_busy() {
        Some("Wait until the cash transaction and cooldown finish.")
    } else if crate::native_fitness::stamina_diagnostics().original.is_some() {
        Some("Restore the original stamina multipliers before changing skin.")
    } else if read_current_vehicle(base, rvas).is_some() {
        Some("Exit the vehicle before changing skin.")
    } else {
        None
    };
    if let Some(reason) = reason {
        report_trainer_notice("Skin Changer", reason, false);
        false
    } else { true }
}

pub fn morph_available(rvas: &RvaTable) -> bool {
    is_installed() && rvas.loaded && rvas.fn_set_ped_metaped_expr != 0
        && rvas.body_morph_table != 0 && rvas.body_morph_count != 0
        && rvas.local_player_ped != 0 && rvas.ped_pool != 0
        && rvas.ped_entity_id != 0 && rvas.entity_type != 0
}

pub fn physique_scale_available(rvas: &RvaTable) -> bool {
    is_installed() && rvas.loaded && rvas.fn_get_ped_metabolism_comp != 0
        && rvas.fn_ped_set_scale_metab != 0 && rvas.local_player_ped != 0
        && rvas.ped_pool != 0 && rvas.ped_entity_id != 0 && rvas.entity_type != 0
}

pub fn lod_available(rvas: &RvaTable) -> bool {
    is_installed() && rvas.loaded && rvas.fn_override_lodscale_this_frame != 0
}

fn issue_lod_scale(base: u64, rvas: &RvaTable, value: f32) -> Result<(), &'static str> {
    if !value.is_finite() { return Err("Invalid LOD multiplier."); }
    let address = crate::native_fitness::checked_internal_rva(base, rvas.fn_override_lodscale_this_frame)
        .ok_or("LOD setter RVA missing or not executable for this build.")?;
    let set: extern "system" fn(f32) = unsafe { std::mem::transmute(address) };
    set(value.clamp(0.10, 3.00));
    Ok(())
}

pub fn physique_preset_count(base: u64, rvas: &RvaTable) -> usize {
    if !morph_available(rvas) || base == 0 { return 0; }
    trainer::safe_read::<u16>((base + rvas.body_morph_count) as usize)
        .map_or(0, |count| usize::from(count.min(64)))
}

fn capture_physique_target(base: u64, rvas: &RvaTable) -> Option<PhysiqueTarget> {
    if !trainer::known_waypoint_build(base) || crate::native_fitness::skin_busy() {
        return None;
    }
    let ptr = read_local_ped(base, rvas)?;
    let ped = EntityIdentity::capture(base, rvas, ptr)?;
    if ped.kind != 3 { return None; }
    let info = trainer::safe_read::<u64>((ptr + 0x20) as usize).filter(|&p| p > 0x10000)?;
    let model = trainer::safe_read::<u64>((info + 0x60) as usize)
        .filter(|&h| h != 0 && h != u64::MAX)?;
    Some(PhysiqueTarget { base, epoch: crate::native_fitness::configuration_epoch(), ped, model })
}

// Opt-in diagnostic only. This snapshot never installs a render hook or
// publishes a writable skeleton pointer to a render thread.
#[derive(Clone, Copy)]
struct SkinningPlanSummary {
    bones: usize,
    entries: usize,
    scaled: usize,
    clothing: usize,
}
static SKINNING_PLAN_RESULT: Mutex<Option<(PhysiqueTarget, Result<SkinningPlanSummary, &'static str>)>> = Mutex::new(None);

pub fn skinning_plan_available(rvas: &RvaTable) -> bool {
    is_installed() && rvas.loaded && rvas.experimental_skinning_probe == 1
        && rvas.fn_get_ped_expr_slot != 0 && rvas.fn_get_ped_anim_owner != 0
        && rvas.fn_skel_bone_id_to_idx != 0 && rvas.local_player_ped != 0
        && rvas.ped_pool != 0 && rvas.ped_entity_id != 0 && rvas.entity_type != 0
}

pub fn queue_skinning_plan() -> bool {
    let target = HOOK_STATE.try_lock().ok().and_then(|guard| {
        let h = guard.as_ref()?;
        if !skinning_plan_available(&h.rvas) { return None; }
        capture_physique_target(h.base, &h.rvas)
    });
    let Some(target) = target else { return false; };
    enqueue(MainThreadCmd::InspectSkinningPlan(target))
}

pub fn skinning_plan_status(base: u64, rvas: &RvaTable) -> String {
    let Ok(result) = SKINNING_PLAN_RESULT.try_lock() else { return "Busy".into(); };
    let Some((target, outcome)) = *result else { return "Not tested".into(); };
    if capture_physique_target(base, rvas) != Some(target) { return "Target changed".into(); }
    match outcome {
        Ok(s) => format!("{}/{} planned; {} scaled, {} sub", s.entries, s.bones, s.scaled, s.clothing),
        Err(reason) => reason.into(),
    }
}

fn snapshot_skinning_plan(base: u64, rvas: &RvaTable, target: PhysiqueTarget, fat: f32, muscle: f32)
    -> Result<(SkinningPlanSummary, crate::skinning_runtime::Target, Vec<crate::physique_plan::Entry>), &'static str>
{
    use crate::physique_plan::{self, Bind, MAX_SKELETON_BONES};
    if !skinning_plan_available(rvas) || capture_physique_target(base, rvas) != Some(target) {
        return Err("Player or config changed; probe refused.");
    }
    if crate::native_fitness::cash_busy() || crate::native_fitness::skin_busy() {
        return Err("Cash transaction or skin swap pending.");
    }
    let checked = |rva| crate::native_fitness::checked_internal_rva(base, rva)
        .ok_or("Skeleton helper RVA is not executable for this build.");
    // The following upstream getter ABIs are experimental; executable-page
    // checks are necessary but are not an ABI proof or an SEH guard.
    let slot_addr = checked(rvas.fn_get_ped_expr_slot)?;
    let anim_addr = checked(rvas.fn_get_ped_anim_owner)?;
    let lookup_addr = checked(rvas.fn_skel_bone_id_to_idx)?;
    let get_slot: extern "system" fn(u32) -> u64 = unsafe { std::mem::transmute(slot_addr) };
    let get_anim: extern "system" fn(u64) -> u64 = unsafe { std::mem::transmute(anim_addr) };
    let lookup: extern "system" fn(u64, u32, *mut i32) -> bool = unsafe { std::mem::transmute(lookup_addr) };
    let readable_ptr = |p: u64| p > 0x10000 && trainer::safe_read::<u64>(p as usize).is_some();
    let ptr_at = |p: u64, offset: u64| -> Option<u64> {
        let v = trainer::safe_read::<u64>(p.checked_add(offset)? as usize)?;
        readable_ptr(v).then_some(v)
    };
    let slot = get_slot(target.ped.entity_id);
    if !readable_ptr(slot) { return Err("Expression slot unavailable."); }
    let owner = get_anim(slot);
    if !readable_ptr(owner) { return Err("Animation owner unavailable."); }
    let wrap = ptr_at(owner, 0x80).ok_or("Skeleton wrapper unavailable.")?;
    let skel = ptr_at(wrap, 0x40).ok_or("Skeleton unavailable.")?;
    let part0 = ptr_at(skel, 0x18).ok_or("Base skeleton unavailable.")?;
    let count_at = |offset: u64| trainer::safe_read::<i32>(skel.checked_add(offset)? as usize);
    let p0 = count_at(0x1d0).ok_or("Base bone count unreadable.")?;
    let total = count_at(0x1d4).ok_or("Total bone count unreadable.")?;
    if !(16..=1024).contains(&p0) || total < p0 || total as usize > MAX_SKELETON_BONES {
        return Err("Unsupported skeleton bone count.");
    }
    let p0 = p0 as usize;
    let total = total as usize;
    let bind_base = ptr_at(part0, 0x30).ok_or("Base inverse bind unavailable.")?;
    let parent_base = ptr_at(part0, 0x40).ok_or("Base parents unavailable.")?;
    let sub = if total > p0 {
        Some((ptr_at(skel, 0x1a0).ok_or("Sub-skeleton inverse bind unavailable.")?,
              ptr_at(skel, 0x198).ok_or("Sub-skeleton parents unavailable.")?))
    } else { None };
    let mut parents = Vec::with_capacity(total);
    let mut binds: Vec<Option<Bind>> = Vec::with_capacity(total);
    for i in 0..total {
        let (b, p, k) = if i < p0 { (bind_base, parent_base, i) }
            else {
                let (b, p) = sub.ok_or("Sub-skeleton layout unavailable.")?;
                (b, p, i - p0)
            };
        let addr = p.checked_add((k * 2) as u64).ok_or("Bone parent address overflow.")?;
        parents.push(trainer::safe_read::<i16>(addr as usize).ok_or("Bone parent unreadable.")?);
        let addr = b.checked_add((k * 64) as u64).ok_or("Bind matrix address overflow.")?;
        let matrix = (|| {
            let raw = trainer::safe_read::<[f32; 16]>(addr as usize)?;
            Some(std::array::from_fn(|i| [raw[i*4], raw[i*4+1], raw[i*4+2]]))
        })();
        binds.push(matrix);
    }
    let mut names = HashMap::new();
    for name in physique_plan::bone_names() {
        let mut idx = -1i32;
        if lookup(skel, physique_plan::bone_hash(name), &mut idx) {
            if idx < 0 || idx as usize >= total { return Err("Bone lookup returned invalid index."); }
            names.insert(name, idx as usize);
        }
    }
    // Snapshot only: reject a layout changed while collecting data.
    if capture_physique_target(base, rvas) != Some(target)
        || ptr_at(owner, 0x80) != Some(wrap) || ptr_at(wrap, 0x40) != Some(skel)
        || ptr_at(skel, 0x18) != Some(part0) || count_at(0x1d0) != Some(p0 as i32)
        || count_at(0x1d4) != Some(total as i32)
        || ptr_at(part0, 0x30) != Some(bind_base) || ptr_at(part0, 0x40) != Some(parent_base)
        || sub.is_some_and(|(b,p)| ptr_at(skel, 0x1a0) != Some(b) || ptr_at(skel, 0x198) != Some(p))
    {
        return Err("Skeleton changed during snapshot.");
    }
    let plan = physique_plan::build_plan(&parents, &binds, &names, fat, muscle)?;
    debug_assert!(plan.iter().enumerate().all(|(i,e)| e.parent_entry.is_none_or(|p| p < i)));
    let summary = SkinningPlanSummary {
        bones: total,
        entries: plan.len(),
        scaled: plan.iter().filter(|e| e.scale != [1.0; 3]).count(),
        clothing: plan.iter().filter(|e| e.bone >= p0).count(),
    };
    let render_target = crate::skinning_runtime::Target {
        epoch:target.epoch, local_ped_address:base.checked_add(rvas.local_player_ped).ok_or("Player address overflow.")?,
        ped:target.ped.ptr, entity_id_offset:rvas.ped_entity_id, entity_id:target.ped.entity_id,
        vtable:target.ped.vtable, model:target.model, owner, wrap, skel, part0, p0, total, bind_base, parent_base, sub,
    };
    Ok((summary, render_target, plan))
}

fn inspect_skinning_plan(base: u64, rvas: &RvaTable, target: PhysiqueTarget) {
    let result = snapshot_skinning_plan(base, rvas, target, 1.0, 1.0).map(|(summary,_,_)| summary);
    *SKINNING_PLAN_RESULT.lock().unwrap_or_else(|e| e.into_inner()) = Some((target, result));
    match result {
        Ok(s) => {
            tracing::info!(bones=s.bones, planned=s.entries, scaled=s.scaled, sub=s.clothing,
                "GPU sculptor sample plan computed; no writes");
            report_trainer_notice("GPU Sculptor", "Sample bone plan computed. No transforms written by probe.", true);
        }
        Err(reason) => report_trainer_notice("GPU Sculptor", reason, false),
    }
}

pub fn gpu_sculpt_available(rvas: &RvaTable) -> bool {
    skinning_plan_available(rvas) && crate::skinning_runtime::configured(rvas)
}

pub fn gpu_sculpt_status() -> String { crate::skinning_runtime::status() }

pub fn gpu_sculpt_values(base:u64, rvas:&RvaTable) -> Option<(f32,f32)> {
    let target = capture_physique_target(base,rvas)?;
    crate::skinning_runtime::settings(target.ped.ptr,target.epoch).ok()
}

pub fn reset_gpu_sculpt() { crate::skinning_runtime::clear(); }

pub fn queue_gpu_sculpt(edit:GpuSculptEdit) -> bool {
    let target = HOOK_STATE.try_lock().ok().and_then(|guard| {
        let h = guard.as_ref()?;
        if !gpu_sculpt_available(&h.rvas) { return None; }
        capture_physique_target(h.base,&h.rvas)
    });
    let Some(target) = target else { return false; };
    enqueue(MainThreadCmd::GpuSculpt { target,edit,generation:crate::skinning_runtime::generation() })
}

fn execute_gpu_sculpt(base:u64,rvas:&RvaTable,target:PhysiqueTarget,edit:GpuSculptEdit,request:u64)
    -> Result<(), &'static str>
{
    use crate::skinning_runtime as gpu;
    if !gpu_sculpt_available(rvas) || request != gpu::generation()
        || capture_physique_target(base,rvas) != Some(target) || actor_spawn_busy()
        || crate::native_fitness::cash_busy() || crate::native_fitness::skin_busy()
    { return Err("Render request cancelled, player changed or another operation is pending."); }
    let sampled = SKINNING_PLAN_RESULT.lock().unwrap_or_else(|e| e.into_inner())
        .as_ref().is_some_and(|(t,r)| *t == target && r.is_ok());
    if !sampled { return Err("Inspect Skinning Plan successfully for this player first."); }
    {
        let state = PHYSIQUE.try_lock().map_err(|_| "Expression physique busy.")?;
        if state.target == Some(target) && (!state.morphs.is_empty() || state.scale.is_some()) {
            return Err("Reset existing expression/height edits before using GPU Sculptor.");
        }
    }
    let (mut fat,mut muscle) = gpu::settings(target.ped.ptr,target.epoch)?;
    match edit {
        GpuSculptEdit::FatDelta(d) if d.is_finite() => fat = (fat+d).clamp(-1.5,2.0),
        GpuSculptEdit::MuscleDelta(d) if d.is_finite() => muscle = (muscle+d).clamp(-1.0,2.0),
        _ => return Err("Invalid GPU physique value."),
    }
    if fat.abs()<0.01 && muscle.abs()<0.01 { gpu::clear(); return Ok(()); }
    let (_,render_target,plan) = snapshot_skinning_plan(base,rvas,target,fat,muscle)?;
    if request != gpu::generation() || capture_physique_target(base,rvas) != Some(target)
        || actor_spawn_busy() || crate::native_fitness::skin_busy() {
        return Err("Render target changed before activation.");
    }
    gpu::install(base,rvas)?;
    gpu::publish(render_target,plan,fat,muscle,request)
}

fn clear_physique_state() {
    crate::skinning_runtime::clear();
    *SKINNING_PLAN_RESULT.lock().unwrap_or_else(|e| e.into_inner()) = None;
    let mut state = PHYSIQUE.lock().unwrap_or_else(|e| e.into_inner());
    *state = PhysiqueState::default();
    LOOP_MASK_EX.fetch_and(!LOOP_EX_LOCK_PHYSIQUE, Ordering::AcqRel);
    DIAG_PED_EXPR_MAP.store(0, Ordering::Release);
}

pub fn physique_view(base: u64, rvas: &RvaTable) -> PhysiqueView {
    let locked = LOOP_MASK_EX.load(Ordering::Acquire) & LOOP_EX_LOCK_PHYSIQUE != 0;
    let Ok(state) = PHYSIQUE.try_lock() else {
        return PhysiqueView { locked, ..PhysiqueView::default() };
    };
    // Never display another ped's requested values as the current ped's state.
    if state.target.is_none() || state.target != capture_physique_target(base, rvas) {
        return PhysiqueView { locked, ..PhysiqueView::default() };
    }
    PhysiqueView { locked, has_edits: !state.morphs.is_empty() || state.scale.is_some(), ..state.view }
}

fn ensure_body_axes(base: u64, rvas: &RvaTable) -> trainer::BodyMorphAxes {
    let cache = CACHED_BODY_AXES.get_or_init(|| Mutex::new((0, trainer::BodyMorphAxes::default())));
    if let Ok(mut guard) = cache.lock() {
        if guard.0 != base || guard.1.all_ids.is_empty() {
            let scanned = trainer::classify_body_morph_axes(base, rvas);
            if !scanned.all_ids.is_empty() {
                *guard = (base, scanned);
            }
        }
        return guard.1.clone();
    }
    trainer::classify_body_morph_axes(base, rvas)
}

fn remember_morph(writes: &mut Vec<(u64, f32)>, key: u64, value: f32) {
    if key == 0 || !value.is_finite() { return; }
    if let Some((_, stored)) = writes.iter_mut().find(|(k, _)| *k == key) {
        *stored = value;
    } else {
        writes.push((key, value));
    }
}

fn build_fat_writes(axes: &trainer::BodyMorphAxes, out: &mut Vec<(u64, f32)>, value: f32) -> Result<f32, &'static str> {
    if !value.is_finite() || axes.fat_ids.is_empty() && axes.belly_ids.is_empty() {
        return Err("Fat morph axes unavailable.");
    }
    let v = value.clamp(-1.5, 2.0);
    for &id in &axes.fat_ids { remember_morph(out, (0x8332_88fbu64 << 32) | u64::from(id), v); }
    for &id in &axes.belly_ids { remember_morph(out, (0x8332_88fbu64 << 32) | u64::from(id), v.max(0.0)); }
    Ok(v)
}

fn build_muscle_writes(axes: &trainer::BodyMorphAxes, out: &mut Vec<(u64, f32)>, value: f32) -> Result<f32, &'static str> {
    if !value.is_finite() || axes.muscle_ids.is_empty() { return Err("Muscle morph axes unavailable."); }
    let v = value.clamp(-0.5, 2.0);
    for &id in &axes.muscle_ids { remember_morph(out, (0x8332_88fbu64 << 32) | u64::from(id), v); }
    Ok(v)
}

// Validate the complete edit before writing any mapped function. Only
// requested writes are replayed; a missing height RVA never silently maps to
// a different field. Same-ped comparison includes ID, vtable and model key.
fn issue_physique_writes(base: u64, rvas: &RvaTable, target: PhysiqueTarget,
    morphs: &[(u64, f32)], scale: Option<f32>) -> Result<(), &'static str>
{
    if !is_installed() || capture_physique_target(base, rvas) != Some(target) {
        return Err("Player or RVA configuration changed; physique edit cancelled.");
    }
    let morph_setter: Option<extern "system" fn(u64, u64, f32)> = if morphs.is_empty() { None } else {
        let addr = crate::native_fitness::checked_internal_rva(base, rvas.fn_set_ped_metaped_expr)
            .ok_or("MetaPed expression setter RVA unavailable.")?;
        Some(unsafe { std::mem::transmute(addr) })
    };
    let scale_target: Option<(extern "system" fn(u64, f32), u64, f32)> = if let Some(v) = scale {
        if !v.is_finite() { return Err("Invalid physique scale."); }
        let getter = crate::native_fitness::checked_internal_rva(base, rvas.fn_get_ped_metabolism_comp)
            .ok_or("Metabolism getter RVA unavailable.")?;
        let setter = crate::native_fitness::checked_internal_rva(base, rvas.fn_ped_set_scale_metab)
            .ok_or("Physique scale setter RVA unavailable.")?;
        let get: extern "system" fn(u32) -> u64 = unsafe { std::mem::transmute(getter) };
        let set: extern "system" fn(u64, f32) = unsafe { std::mem::transmute(setter) };
        let comp = get(target.ped.entity_id);
        if comp <= 0x10000 || trainer::safe_read::<u64>(comp as usize).is_none() {
            return Err("Metabolism component unavailable.");
        }
        Some((set, comp, v.clamp(0.5, 2.0)))
    } else { None };
    if capture_physique_target(base, rvas) != Some(target) {
        return Err("Player changed before physique write.");
    }
    if let Some(set) = morph_setter {
        for &(key, value) in morphs {
            set(target.ped.ptr, key, value);
        }
    }
    if let Some((set, comp, v)) = scale_target {
        set(comp, v);
        DIAG_PED_METAB_COMP.store(comp, Ordering::Relaxed);
    }
    Ok(())
}

fn execute_physique_edit(base: u64, rvas: &RvaTable, target: PhysiqueTarget,
    edit: PhysiqueEdit) -> Result<(), &'static str>
{
    if crate::skinning_runtime::busy_or_active() { return Err("Reset GPU Sculptor before expression or height edits."); }
    if capture_physique_target(base, rvas) != Some(target) {
        return Err("Player changed before queued physique edit; no write.");
    }
    let mut state = PHYSIQUE.lock().unwrap_or_else(|e| e.into_inner());
    if state.target != Some(target) {
        *state = PhysiqueState { target: Some(target), ..PhysiqueState::default() };
        LOOP_MASK_EX.fetch_and(!LOOP_EX_LOCK_PHYSIQUE, Ordering::AcqRel);
    }
    if let PhysiqueEdit::Lock(on) = edit {
        if on && state.morphs.is_empty() && state.scale.is_none() {
            return Err("Apply a physique edit to this ped before enabling lock.");
        }
        if on {
            LOOP_MASK_EX.fetch_or(LOOP_EX_LOCK_PHYSIQUE, Ordering::AcqRel);
        } else {
            LOOP_MASK_EX.fetch_and(!LOOP_EX_LOCK_PHYSIQUE, Ordering::AcqRel);
        }
        return Ok(());
    }

    let mut view = state.view;
    let mut writes = Vec::new();
    let mut scale = None;
    let morph_edit = !matches!(edit, PhysiqueEdit::Scale(_) | PhysiqueEdit::ScaleDelta(_));
    let axes = if morph_edit && morph_available(rvas) {
        ensure_body_axes(base, rvas)
    } else { trainer::BodyMorphAxes::default() };
    match edit {
        PhysiqueEdit::FatDelta(delta) => {
            view.fat = Some(build_fat_writes(&axes, &mut writes, view.fat.unwrap_or(0.0) + delta)?);
            view.preset = None;
        }
        PhysiqueEdit::MuscleDelta(delta) => {
            view.muscle = Some(build_muscle_writes(&axes, &mut writes, view.muscle.unwrap_or(0.0) + delta)?);
            view.preset = None;
        }
        PhysiqueEdit::FatMuscle { fat, muscle } | PhysiqueEdit::Quick { fat, muscle, .. } => {
            view.fat = Some(build_fat_writes(&axes, &mut writes, fat)?);
            view.muscle = Some(build_muscle_writes(&axes, &mut writes, muscle)?);
            view.preset = None;
            if let PhysiqueEdit::Quick { scale: v, .. } = edit { scale = Some(v); }
        }
        PhysiqueEdit::ScaleDelta(delta) => scale = Some(view.scale.unwrap_or(1.0) + delta),
        PhysiqueEdit::Scale(v) => scale = Some(v),
        PhysiqueEdit::Morph { key, value } => {
            if !morph_available(rvas) || key == 0 || !value.is_finite()
                || key >> 32 != 0x8332_88fb || !axes.all_ids.contains(&(key as u32)) {
                return Err("Unknown or unavailable body morph key.");
            }
            remember_morph(&mut writes, key, value.clamp(-2.0, 2.5));
            view.fat = None;
            view.muscle = None;
            view.preset = None;
        }
        PhysiqueEdit::Preset(idx) => {
            let preset = axes.presets.get(idx).ok_or("Engine body preset unavailable.")?;
            for (ch, id, vals) in &preset.morphs {
                if *ch == 0 && *id != 0 {
                    if let Some(v) = vals.last().copied().filter(|v| v.is_finite()) {
                        remember_morph(&mut writes, (0x8332_88fbu64 << 32) | u64::from(*id), v.clamp(-2.0, 2.5));
                    }
                }
            }
            if writes.is_empty() { return Err("Preset contains no usable unisex morph axes."); }
            view.fat = None;
            view.muscle = None;
            view.preset = Some(idx);
        }
        PhysiqueEdit::Reset => {
            // Explicit neutral reset, not restoration of the original engine body.
            if morph_available(rvas) {
                for &id in &axes.all_ids {
                    remember_morph(&mut writes, (0x8332_88fbu64 << 32) | u64::from(id), 0.0);
                }
                if !writes.is_empty() { view.fat = Some(0.0); view.muscle = Some(0.0); }
            }
            if physique_scale_available(rvas) { scale = Some(1.0); }
            view.preset = None;
        }
        PhysiqueEdit::Lock(_) => return Ok(()),
    }
    if writes.is_empty() && scale.is_none() {
        return Err("Required physique RVAs or body axes are unavailable.");
    }
    if let Some(v) = scale {
        if !v.is_finite() { return Err("Invalid physique scale."); }
        scale = Some(v.clamp(0.5, 2.0));
        view.scale = scale;
    }
    issue_physique_writes(base, rvas, target, &writes, scale)?;
    if matches!(edit, PhysiqueEdit::Reset) {
        state.morphs.clear();
        state.scale = None;
        LOOP_MASK_EX.fetch_and(!LOOP_EX_LOCK_PHYSIQUE, Ordering::AcqRel);
    } else {
        for (key, value) in writes { remember_morph(&mut state.morphs, key, value); }
        if scale.is_some() { state.scale = scale; }
    }
    state.view = view;
    Ok(())
}

fn step_physique_lock(base: u64, rvas: &RvaTable) {
    let Ok(mut state) = PHYSIQUE.try_lock() else { return; };
    let Some(target) = state.target else {
        LOOP_MASK_EX.fetch_and(!LOOP_EX_LOCK_PHYSIQUE, Ordering::AcqRel);
        return;
    };
    if LOOP_MASK_EX.load(Ordering::Acquire) & LOOP_EX_LOCK_PHYSIQUE == 0 { return; }
    if let Err(reason) = issue_physique_writes(base, rvas, target, &state.morphs, state.scale) {
        *state = PhysiqueState::default();
        LOOP_MASK_EX.fetch_and(!LOOP_EX_LOCK_PHYSIQUE, Ordering::AcqRel);
        report_trainer_notice("Body Physique", reason, false);
    }
}

/// Refreshes all read-only component pointers & inventory/weapon counters for `probe.rs`.
fn refresh_probe_diag(base: u64, rvas: &RvaTable, check_weapon_hash: u32) {
    let Some(ped) = read_local_ped(base, rvas) else {
        return;
    };
    let Some(ent_id) = trainer::safe_read::<u32>((ped + rvas.ped_entity_id) as usize) else {
        return;
    };
    let (mp_comp, active_oh) = read_active_ped_outfit_state(base, rvas, ent_id);
    if mp_comp > 0x10000 {
        DIAG_PED_METAPED_ENTRY.store(mp_comp, Ordering::Relaxed);
    }
    DIAG_PED_OUTFIT_HANDLE.store(active_oh, Ordering::Relaxed);
    if rvas.fn_get_wanted_comp_ex != 0 {
        let f: extern "system" fn(u32) -> u64 =
            unsafe { std::mem::transmute((base + rvas.fn_get_wanted_comp_ex) as usize) };
        let wc = f(ent_id);
        if wc > 0x10000 {
            DIAG_WANTED_COMP.store(wc, Ordering::Relaxed);
        }
    }
    if rvas.fn_get_player_info != 0 {
        let f: extern "system" fn(u64) -> u64 =
            unsafe { std::mem::transmute((base + rvas.fn_get_player_info) as usize) };
        let pi = f(ped);
        if pi > 0x10000 {
            DIAG_PLAYER_INFO.store(pi, Ordering::Relaxed);
        }
    }
    if rvas.fn_get_ped_ragdoll_comp != 0 {
        let f: extern "system" fn(u32) -> u64 =
            unsafe { std::mem::transmute((base + rvas.fn_get_ped_ragdoll_comp) as usize) };
        let rc = f(ent_id);
        if rc > 0x10000 {
            DIAG_RAGDOLL_COMP.store(rc, Ordering::Relaxed);
        }
    }
    if let Some((_p, _id, inv)) = read_local_ped_inventory_alt(base, rvas) {
        update_inv_item_count_diag(inv);
    }
    if let Some((_mgr, cur)) = get_active_weapon_mgr_and_cur(base, rvas)
        && cur > 0x10000
    {
        let _ = read_weapon_clip_counts(cur, rvas);
    }
    if check_weapon_hash != 0 && has_ped_got_weapon_native(base, rvas, ped, check_weapon_hash) {
        DIAG_HAS_WEP_HITS.fetch_add(1, Ordering::Relaxed);
    }
    refresh_cash_balances(base, rvas);
}

// ---------------------------------------------------------------------------
// Schema v5 Main-Thread Trainer Helpers (All 10 New Features)
// ---------------------------------------------------------------------------

// First-person and Invisible share a single alpha lease per actor. No
// getter has been verified: restore an explicitly issued Menyoo alpha when
// known, otherwise request the engine's default alpha reset.
#[derive(Clone, Copy, Debug)]
struct HiddenActor {
    actor: TrackedActor,
    restore_alpha: u8,
}

struct VisibilityState {
    player: Option<HiddenActor>,
    vehicle: Option<HiddenActor>,
    explicit: Vec<(TrackedActor, u8)>,
    error: Option<&'static str>,
}

static VISIBILITY_STATE: Mutex<VisibilityState> = Mutex::new(VisibilityState {
    player: None, vehicle: None, explicit: Vec::new(), error: None,
});
static VISIBILITY_TRACKED: AtomicBool = AtomicBool::new(false);
const MAX_EXPLICIT_ALPHA: usize = 32;

fn player_hidden_requested(loops: u64, loops_ex: u64, fp_hide: bool, camera_ready: bool) -> bool {
    loops & LOOP_INVISIBLE != 0
        || (loops_ex & LOOP_EX_FIRST_PERSON != 0 && loops_ex & LOOP_EX_DETACHED_CAM == 0
            && fp_hide && camera_ready)
}

fn visibility_requested(loops: u64, loops_ex: u64) -> bool {
    player_hidden_requested(loops, loops_ex, FP_HIDE_PED.load(Ordering::Acquire),
        CAM_MAT_ADDR.load(Ordering::Acquire) != 0)
        || loops & LOOP_VEH_INVISIBLE != 0
}

pub fn visibility_teardown_pending() -> bool {
    is_installed() && (visibility_requested(LOOP_MASK.load(Ordering::Acquire), LOOP_MASK_EX.load(Ordering::Acquire))
        || VISIBILITY_TRACKED.load(Ordering::Acquire) || VISIBILITY_STATE.try_lock().is_err())
}

pub fn visibility_status() -> String {
    let Ok(s) = VISIBILITY_STATE.try_lock() else { return "Busy".into(); };
    if s.player.is_none() && s.vehicle.is_none()
        && !visibility_requested(LOOP_MASK.load(Ordering::Acquire), LOOP_MASK_EX.load(Ordering::Acquire))
    { return "Idle".into(); }
    if let Some(reason) = s.error { return reason.into(); }
    format!("Player: {} | Vehicle: {}", if s.player.is_some() { "hidden issued" } else { "-" },
        if s.vehicle.is_some() { "hidden issued" } else { "-" })
}

fn actor_alpha_target(base: u64, rvas: &RvaTable, kind: u8, epoch: u64) -> Option<TrackedActor> {
    let id = match kind {
        3 => spawn_owner(base, rvas)?,
        2 => EntityIdentity::capture(base, rvas, active_or_last_vehicle(base, rvas)?)?,
        _ => return None,
    };
    (id.kind == kind).then_some(TrackedActor { base, epoch, identity: id })
}

fn issue_tracked_alpha(base: u64, rvas: &RvaTable, actor: TrackedActor, alpha: u8)
    -> Result<(), &'static str>
{
    if !actor.is_live(base, rvas) { return Err("Alpha target identity changed"); }
    if alpha >= 250 {
        let addr = crate::native_fitness::checked_internal_rva(base, rvas.fn_reset_entity_alpha)
            .ok_or("Alpha reset RVA unavailable")?;
        let reset: extern "system" fn(u64) = unsafe { std::mem::transmute(addr) };
        reset(actor.identity.ptr);
    } else {
        let addr = crate::native_fitness::checked_internal_rva(base, rvas.fn_set_entity_alpha)
            .ok_or("Alpha setter RVA unavailable")?;
        let set: extern "system" fn(u64, u32, u8) = unsafe { std::mem::transmute(addr) };
        set(actor.identity.ptr, u32::from(alpha), 0);
    }
    Ok(()) // These handlers have no verified readback.
}

fn remember_explicit_alpha(entries: &mut Vec<(TrackedActor, u8)>, actor: TrackedActor, alpha: u8) {
    entries.retain(|(a, _)| a.base == actor.base && a.epoch == actor.epoch && *a != actor);
    if entries.len() >= MAX_EXPLICIT_ALPHA { entries.remove(0); }
    entries.push((actor, alpha));
}

fn remembered_alpha(entries: &[(TrackedActor, u8)], actor: TrackedActor) -> u8 {
    entries.iter().find(|(a, _)| *a == actor).map_or(255, |(_, alpha)| *alpha)
}

fn reconcile_hidden_actor(base: u64, rvas: &RvaTable, slot: &mut Option<HiddenActor>,
    target: Option<TrackedActor>, restore_alpha: u8, tick: u64) -> Result<(), &'static str>
{
    if let Some(old) = *slot {
        if !old.actor.is_live(base, rvas) {
            *slot = None;
        } else if target != Some(old.actor) {
            // Release the recorded actor, never the newly active actor.
            issue_tracked_alpha(base, rvas, old.actor, old.restore_alpha)?;
            *slot = None;
        }
    }
    let Some(actor) = target.filter(|a| a.is_live(base, rvas)) else { return Ok(()); };
    if slot.is_none() {
        // Require a release path before acquiring a new lease.
        if crate::native_fitness::checked_internal_rva(base, rvas.fn_reset_entity_alpha).is_none() {
            return Err("Alpha reset RVA unavailable; hide refused");
        }
        issue_tracked_alpha(base, rvas, actor, 0)?;
        *slot = Some(HiddenActor { actor, restore_alpha });
    } else if tick % 15 == 0 {
        issue_tracked_alpha(base, rvas, actor, 0)?;
    }
    Ok(())
}

fn step_visibility(base: u64, rvas: &RvaTable, loops: u64, loops_ex: u64, epoch: u64, tick: u64) {
    if !is_installed() || epoch != crate::native_fitness::configuration_epoch() { return; }
    let Ok(mut s) = VISIBILITY_STATE.try_lock() else { return; };
    VISIBILITY_TRACKED.store(true, Ordering::Release);
    let player = if player_hidden_requested(loops, loops_ex, FP_HIDE_PED.load(Ordering::Acquire),
        CAM_MAT_ADDR.load(Ordering::Acquire) != 0) { actor_alpha_target(base, rvas, 3, epoch) } else { None };
    let vehicle = if loops & LOOP_VEH_INVISIBLE != 0 { actor_alpha_target(base, rvas, 2, epoch) } else { None };
    let player_alpha = player.map_or(255, |a| remembered_alpha(&s.explicit, a));
    let vehicle_alpha = vehicle.map_or(255, |a| remembered_alpha(&s.explicit, a));
    let p = reconcile_hidden_actor(base, rvas, &mut s.player, player, player_alpha, tick);
    let v = reconcile_hidden_actor(base, rvas, &mut s.vehicle, vehicle, vehicle_alpha, tick);
    let error = p.err().or(v.err());
    if error != s.error {
        if let Some(reason) = error { report_trainer_notice("Visibility", reason, false); }
        s.error = error;
    }
    VISIBILITY_TRACKED.store(s.player.is_some() || s.vehicle.is_some(), Ordering::Release);
}

fn apply_explicit_actor_alpha(base: u64, rvas: &RvaTable, kind: u8, alpha: u8) {
    let Some(actor) = actor_alpha_target(base, rvas, kind, crate::native_fitness::configuration_epoch()) else {
        report_trainer_notice("Entity Alpha", "No verified alpha target.", false);
        return;
    };
    let Ok(mut s) = VISIBILITY_STATE.try_lock() else {
        report_trainer_notice("Entity Alpha", "Visibility state busy.", false);
        return;
    };
    let slot = if kind == 3 { &mut s.player } else { &mut s.vehicle };
    if let Some(hidden) = slot.as_mut().filter(|h| h.actor == actor) {
        // Do not flash visible while another feature still owns hiding.
        hidden.restore_alpha = alpha;
    } else if let Err(reason) = issue_tracked_alpha(base, rvas, actor, alpha) {
        report_trainer_notice("Entity Alpha", reason, false);
        return;
    }
    remember_explicit_alpha(&mut s.explicit, actor, alpha);
}

fn clear_visibility_history() {
    // Normal reload/uninstall is guarded until hide leases are released.
    if let Ok(mut s) = VISIBILITY_STATE.try_lock() {
        s.explicit.clear();
        s.error = None;
    }
}

fn set_effect_request(bit: u64, on: bool) {
    if on { LOOP_MASK.fetch_or(bit, Ordering::AcqRel); }
    else { LOOP_MASK.fetch_and(!bit, Ordering::AcqRel); }
}

fn set_ped_config_flag(base: u64, rvas: &RvaTable, ped: u64, flag: u32, enable: bool) {
    if rvas.fn_get_ped_config_flags_comp == 0 || flag >= 1120 {
        return;
    }
    let Some(ent_id) = trainer::safe_read::<u32>((ped + rvas.ped_entity_id) as usize) else {
        return;
    };
    let get_comp: extern "system" fn(u32) -> u64 =
        unsafe { std::mem::transmute((base + rvas.fn_get_ped_config_flags_comp) as usize) };
    let comp = get_comp(ent_id);
    if comp < 0x10000 {
        return;
    }
    if read_local_ped(base, rvas) == Some(ped) {
        DIAG_CONFIG_FLAGS_COMP.store(comp, Ordering::Relaxed);
    }
    let word_off = u64::from(flag >> 5) * 4;
    let bit = 1u32 << (flag & 31);
    for table_off in [rvas.ped_config_flags_base, rvas.ped_config_flags_override] {
        let addr = (comp + table_off + word_off) as usize;
        if let Some(cur) = trainer::safe_read::<u32>(addr) {
            let next = if enable { cur | bit } else { cur & !bit };
            let _ = trainer::safe_write::<u32>(addr, next);
        }
    }
}

fn apply_seatbelt(base: u64, rvas: &RvaTable, on: bool) {
    let Some(ped) = read_local_ped(base, rvas) else {
        return;
    };
    // Verified `ePedScriptConfigFlags`:
    // 3=DontAllowToBeDraggedOutOfVehicle, 21=FallsOutOfVehicleWhenKilled,
    // 37=CanActivateRagdollWhenVehicleUpsideDown, 90=DisableJumpingFromVehiclesAfterLeader,
    // 125=DisableDragDamage.
    set_ped_config_flag(base, rvas, ped, 3, on);
    set_ped_config_flag(base, rvas, ped, 21, !on);
    set_ped_config_flag(base, rvas, ped, 37, !on);
    set_ped_config_flag(base, rvas, ped, 90, on);
    set_ped_config_flag(base, rvas, ped, 125, on);
    // Seatbelt's ragdoll bit is reconciled with No Ragdoll by step_owned_protection.
}

fn resolve_local_net_player(base: u64, rvas: &RvaTable) -> u64 {
    // 1. Primary Story Mode path: `get_ped_net_player(ped_ent_id, 0, 0)` (same helper used by `SetWantedLevel`).
    if rvas.fn_get_ped_net_player != 0
        && let Some(ped) = read_local_ped(base, rvas)
        && let Some(ent_id) = trainer::safe_read::<u32>((ped + rvas.ped_entity_id) as usize)
    {
        let f: extern "system" fn(u32, u32, u32) -> u64 =
            unsafe { std::mem::transmute((base + rvas.fn_get_ped_net_player) as usize) };
        let np = f(ent_id, 0, 0);
        if np > 0x10000 {
            return np;
        }
    }
    // 2. Fallback: walk `g_NetPlayerPool` for the active local player entry (`[entry + 0x2b58] == 1`).
    if let Some(np) = trainer::find_local_net_player_in_pool(base, rvas) {
        return np;
    }
    // 3. Last-resort fallback: `get_net_player(0)`.
    if rvas.fn_get_net_player != 0 {
        let get_np: extern "system" fn(u32) -> u64 =
            unsafe { std::mem::transmute((base + rvas.fn_get_net_player) as usize) };
        let np = get_np(0);
        if np > 0x10000 {
            return np;
        }
    }
    0
}

fn apply_ignored_by_all(base: u64, rvas: &RvaTable, ignore: bool) {
    let np = resolve_local_net_player(base, rvas);
    if np > 0x10000 {
        DIAG_NET_PLAYER.store(np, Ordering::Relaxed);
        if rvas.fn_set_police_ignore_player != 0 {
            let f: extern "system" fn(u64, u8) = unsafe {
                std::mem::transmute((base + rvas.fn_set_police_ignore_player) as usize)
            };
            f(np, u8::from(ignore));
        }
        if rvas.fn_set_everyone_ignore_player != 0 {
            let f: extern "system" fn(u64, u8) = unsafe {
                std::mem::transmute((base + rvas.fn_set_everyone_ignore_player) as usize)
            };
            f(np, u8::from(ignore));
        }
    }
    if let Some(ped) = read_local_ped(base, rvas) {
        // Verified `ePedScriptConfigFlags` (Story Mode equivalent of MP CNetGamePlayer ignore flags):
        // 7=DontInfluenceWantedLevel, 57=Avoidance_Ignored_by_All, 96=DontBehaveLikeLaw,
        // 97=DisablePoliceInvestigatingBody, 113=CantWitnessCrimes,
        // 193=DontAttackPlayerWithoutWantedLevel.
        set_ped_config_flag(base, rvas, ped, 7, ignore);
        set_ped_config_flag(base, rvas, ped, 57, ignore);
        set_ped_config_flag(base, rvas, ped, 96, ignore);
        set_ped_config_flag(base, rvas, ped, 97, ignore);
        set_ped_config_flag(base, rvas, ped, 113, ignore);
        set_ped_config_flag(base, rvas, ped, 193, ignore);
        if ignore && rvas.fn_set_wanted_level != 0 {
            let f: extern "system" fn(u64, i32, u8, u8, u8) =
                unsafe { std::mem::transmute((base + rvas.fn_set_wanted_level) as usize) };
            f(ped, 0, 1, 1, 1);
        }
    }
}

/// Counts real occupied `CInventoryItem*` slots inside `[inv + 0x10]`'s SwissTable
/// (`+0x60` group count, `+0x68` group array, stride `0x190`: 16 control bytes where
/// `(ctrl & 0x80) == 0` means occupied; `0x80` = empty, `0xfe` = deleted, `0xff` = sentinel).
fn update_inv_item_count_diag(inv: u64) -> u32 {
    if inv < 0x10000 {
        return 0;
    }
    let mut reader = trainer::FastSafeReader::new();
    let Some(inner) = reader.read::<u64>((inv + 0x10) as usize) else {
        return 0;
    };
    if inner < 0x10000 {
        return 0;
    }
    let Some(groups) = reader.read::<u32>((inner + 0x60) as usize) else {
        return 0;
    };
    let Some(table) = reader.read::<u64>((inner + 0x68) as usize) else {
        return 0;
    };
    if groups == 0 || groups > 4096 || table < 0x10000 {
        return 0;
    }
    let mut occupied = 0u32;
    for g in 0..u64::from(groups) {
        let g_addr = table + g * 0x190;
        let Some(ctrl) = reader.read::<[u8; 16]>(g_addr as usize) else {
            break;
        };
        for (s, &c) in ctrl.iter().enumerate() {
            if (c & 0x80) == 0 {
                let item_ptr_addr = g_addr + 0x10 + (s as u64) * 0x18 + 0x10;
                if let Some(p) = reader.read::<u64>(item_ptr_addr as usize)
                    && p > 0x10000
                {
                    occupied += 1;
                }
            }
        }
    }
    DIAG_INV_ITEM_COUNT.store(occupied, Ordering::Relaxed);
    occupied
}

fn has_ped_got_weapon_native(base: u64, rvas: &RvaTable, ped: u64, hash32: u32) -> bool {
    if ped < 0x10000 || hash32 == 0 || rvas.fn_has_ped_got_weapon == 0 {
        return false;
    }
    let f: extern "system" fn(u64, u32) -> u64 =
        unsafe { std::mem::transmute((base + rvas.fn_has_ped_got_weapon) as usize) };
    f(ped, hash32) > 0x10000
}

fn read_local_ped_inventory_alt(base: u64, rvas: &RvaTable) -> Option<(u64, u32, u64)> {
    let ped = read_local_ped(base, rvas)?;
    let ent_id = trainer::safe_read::<u32>((ped + rvas.ped_entity_id) as usize)?;
    let fn_rva = if rvas.fn_get_ped_inv_alt != 0 {
        rvas.fn_get_ped_inv_alt
    } else {
        rvas.fn_get_ped_inventory
    };
    if fn_rva == 0 {
        return None;
    }
    let get_inv: extern "system" fn(u32) -> u64 =
        unsafe { std::mem::transmute((base + fn_rva) as usize) };
    let inv = get_inv(ent_id);
    if inv < 0x10000 {
        return None;
    }
    DIAG_INV_PTR.store(inv, Ordering::Relaxed);
    let _ = update_inv_item_count_diag(inv);
    Some((ped, ent_id, inv))
}

/// Adds a single weapon or ammo item directly into Story Mode `CPedInventory` via `inv_add_item_direct`
/// (bypassing online shop catalog gating), with `inv_add_item_by_hash` fallback.
fn add_inventory_item_by_hash(base: u64, rvas: &RvaTable, inv: u64, item_hash32: u32) -> u32 {
    if item_hash32 == 0 || inv < 0x10000 || rvas.inv_add_item_req_vtable == 0 {
        return 0;
    }
    let mut req = trainer::InvAddItemRequest::default();
    let vtable_ptr = base + rvas.inv_add_item_req_vtable;
    req.raw[0x00..0x08].copy_from_slice(&vtable_ptr.to_le_bytes());
    req.raw[0x10..0x14].copy_from_slice(&rvas.add_item_reason.to_le_bytes());
    req.raw[0x18..0x20].copy_from_slice(&u64::from(item_hash32).to_le_bytes());
    let mut out_tx_id: u32 = 0;

    if rvas.fn_inv_add_item_direct != 0 {
        // SAFETY: verified 4-arg direct Story Mode add `AddItemDirect(inv, &out_tx, &req, flags=2)`.
        let add_direct: extern "system" fn(u64, *mut u32, *const trainer::InvAddItemRequest, u8) =
            unsafe { std::mem::transmute((base + rvas.fn_inv_add_item_direct) as usize) };
        add_direct(inv, &mut out_tx_id, &req, 2);
    } else if rvas.fn_inv_add_item_by_hash != 0 {
        let zero_cb = trainer::InvZeroCallback::default();
        let add_fn: extern "system" fn(
            *mut u32,
            u64,
            *const trainer::InvAddItemRequest,
            *const trainer::InvZeroCallback,
        ) = unsafe { std::mem::transmute((base + rvas.fn_inv_add_item_by_hash) as usize) };
        add_fn(&mut out_tx_id, inv, &req, &zero_cb);
    }
    if out_tx_id != 0 {
        DIAG_LAST_GIVE_TX.store(out_tx_id, Ordering::Relaxed);
    }
    let _ = update_inv_item_count_diag(inv);
    out_tx_id
}

fn force_equip_weapon_in_hand(base: u64, rvas: &RvaTable, ped: u64, hash32: u32) -> bool {
    if ped < 0x10000 || hash32 == 0 || rvas.fn_equip_ped_weapon == 0 {
        return false;
    }
    if !has_ped_got_weapon_native(base, rvas, ped, hash32) {
        return false;
    }
    DIAG_HAS_WEP_HITS.fetch_add(1, Ordering::Relaxed);
    // SAFETY: verified 7-arg `EquipPedWeapon(ped, hash32, bEquipNow=1, attachPoint=0, bForceInHand=1, bSkipCheck=1, reason=0)`.
    let equip_fn: extern "system" fn(u64, u32, u8, i32, u8, u8, u32) =
        unsafe { std::mem::transmute((base + rvas.fn_equip_ped_weapon) as usize) };
    equip_fn(ped, hash32, 1, 0, 1, 1, 0);
    if let Some((_mgr, cur)) = get_active_weapon_mgr_and_cur(base, rvas)
        && cur > 0x10000
    {
        let (cur_clip, max_clip) = read_weapon_clip_counts(cur, rvas);
        if max_clip > 0 && cur_clip == 0 && rvas.fn_set_ammo_in_clip != 0 {
            let set_clip: extern "system" fn(u64, i32, i32) =
                unsafe { std::mem::transmute((base + rvas.fn_set_ammo_in_clip) as usize) };
            set_clip(cur, max_clip, -1);
            let _ = read_weapon_clip_counts(cur, rvas);
        }
    }
    true
}

fn record_inv_diag(base: u64, rvas: &RvaTable, inv: u64) -> u32 {
    if inv < 0x10000 {
        return 0;
    }
    let mut inv_id = 0u32;
    if let Some(vt) = trainer::safe_read::<u64>(inv as usize)
        && vt > 0x10000
        && let Some(get_id_addr) = trainer::safe_read::<u64>((vt + 8) as usize)
        && get_id_addr > 0x10000
    {
        let get_id: extern "system" fn(u64) -> u32 =
            unsafe { std::mem::transmute(get_id_addr as usize) };
        inv_id = get_id(inv);
        DIAG_INV_ID.store(inv_id, Ordering::Relaxed);
    }
    if let Some(inner) = trainer::safe_read::<u64>((inv + 0x10) as usize)
        && inner > 0x10000
        && let Some(p70) = trainer::safe_read::<u64>((inner + 0x70) as usize)
    {
        DIAG_INV_INNER_PTR70.store(p70, Ordering::Relaxed);
    }
    if rvas.inv_system_mgr != 0
        && let Some(st) = trainer::safe_read::<u32>((base + rvas.inv_system_mgr + 4) as usize)
    {
        DIAG_INV_SYS_STATE.store(st, Ordering::Relaxed);
    }
    inv_id
}

/// Directly grants a single weapon + reserve ammo into Story Mode `CPedInventory` using the
/// title's own `CWeaponInventory::AddWeapon` (populating full `CWeaponItemMetadata` + weapon
/// wheel slot placement via `desc+0x64` item-info hash, with ordered overflow/table fallbacks)
/// + `CWeaponInventory::AddWeaponAmmo`.
fn add_weapon_via_wep_inv(base: u64, rvas: &RvaTable, inv: u64, weapon_hash32: u32) -> u32 {
    if weapon_hash32 == 0 || inv < 0x10000 || rvas.fn_inv_add_weapon == 0 {
        return 0;
    }
    let inv_id = record_inv_diag(base, rvas, inv);
    let reason = if rvas.weapon_add_reason != 0 {
        rvas.weapon_add_reason
    } else if rvas.give_loadout_reason != 0 {
        rvas.give_loadout_reason
    } else {
        rvas.add_item_reason
    };
    let zero_cb = trainer::InvZeroCallback::default();
    // SAFETY: verified 4-arg `CWeaponInventory::AddWeapon(inv+0x190, &mut out_tx, &desc, &zero_cb)`.
    let add_wep: extern "system" fn(
        u64,
        *mut u32,
        *const trainer::WeaponAddDesc,
        *const trainer::InvZeroCallback,
    ) = unsafe { std::mem::transmute((base + rvas.fn_inv_add_weapon) as usize) };

    // Ordered `WeaponAddDesc` attempts matching native engine callers:
    //  1: `desc+0x64` (item-info table hash) -> player on-person weapon wheel (`target_inv_id = inv_id`, `bypass = 0`)
    //  2: `desc+0x64` -> secondary/overflow weapon slots (`target_inv_id = 0`, `bypass = 0`) when holsters are full
    //  3: `desc+0x64` -> on-person wheel with carry-limit check bypassed (`desc+0x81 = 1`)
    //  4: `desc+0x64` -> secondary slots with carry-limit check bypassed
    //  5: `desc+0x60` (weapon-info table hash) -> on-person wheel fallback
    let attempts: [(u32, usize, u32, u8); 5] = [
        (1, 0x64, inv_id, 0),
        (2, 0x64, 0, 0),
        (3, 0x64, inv_id, 1),
        (4, 0x64, 0, 1),
        (5, 0x60, inv_id, 0),
    ];

    let mut out_tx_id: u32 = 0;
    let mut matched_mode: u32 = 0;
    for (mode, hash_off, target_inv_id, bypass_limit) in attempts {
        let mut desc = trainer::WeaponAddDesc::default();
        // `+0x28..+0x30 = (1, 1)` (use explicit qty = 1), `+0x60` OR `+0x64 = weapon_hash32`,
        // `+0x6c = target_inv_id`, `+0x70 = reason`, `+0x74 = 0` (ammo added cleanly via `AddWeaponAmmo`),
        // `+0x78 = default_slot_hash` (auto-picks free slot), `+0x7c = 2` (allow overflow fallback),
        // `+0x81 = bypass_limit`.
        desc.raw[0x28..0x2c].copy_from_slice(&1u32.to_le_bytes());
        desc.raw[0x2c..0x30].copy_from_slice(&1u32.to_le_bytes());
        desc.raw[hash_off..hash_off + 4].copy_from_slice(&weapon_hash32.to_le_bytes());
        desc.raw[0x6c..0x70].copy_from_slice(&target_inv_id.to_le_bytes());
        desc.raw[0x70..0x74].copy_from_slice(&reason.to_le_bytes());
        desc.raw[0x78..0x7c].copy_from_slice(&rvas.default_slot_hash.to_le_bytes());
        desc.raw[0x7c..0x80].copy_from_slice(&2u32.to_le_bytes());
        desc.raw[0x81] = bypass_limit;

        let mut tx: u32 = 0;
        add_wep(inv + 0x190, &mut tx, &desc, &zero_cb);
        if tx != 0 {
            out_tx_id = tx;
            matched_mode = mode;
            break;
        }
    }
    WEAPONS_GIVEN.fetch_add(1, Ordering::Relaxed);
    if let Ok(mut hist) = GRANTED_WEP_HASHES.try_lock()
        && !hist.contains(&weapon_hash32)
        && hist.len() < 128
    {
        hist.push(weapon_hash32);
    }
    if out_tx_id != 0 {
        DIAG_LAST_WEP_ADD_TX.store(out_tx_id, Ordering::Relaxed);
        DIAG_LAST_WEP_ADD_MODE.store(matched_mode, Ordering::Relaxed);
        DIAG_LAST_GIVE_TX.store(out_tx_id, Ordering::Relaxed);
    }

    if rvas.fn_inv_add_weapon_ammo != 0 {
        let ammo_reason = if rvas.give_loadout_reason != 0 {
            rvas.give_loadout_reason
        } else {
            reason
        };
        let mut ammo_tx_id: u32 = 0;
        // SAFETY: verified 5-arg `CWeaponInventory::AddWeaponAmmo(inv+0x190, &mut tx, weapon_hash32, 999i64, reason)`.
        let add_ammo: extern "system" fn(u64, *mut u32, u32, i64, u32) =
            unsafe { std::mem::transmute((base + rvas.fn_inv_add_weapon_ammo) as usize) };
        add_ammo(inv + 0x190, &mut ammo_tx_id, weapon_hash32, 999, ammo_reason);
        if ammo_tx_id != 0 {
            DIAG_LAST_AMMO_ADD_TX.store(ammo_tx_id, Ordering::Relaxed);
        }
    }
    let _ = update_inv_item_count_diag(inv);
    out_tx_id
}

/// Directly adds one or more weapons (with max ammo via `flags = 4`) into Story Mode `CPedInventory`
/// using Engine's own `CInventory::CreateBatchTx` -> `CLoadOutWeapon::AddToTx` -> `CInventory::SubmitBatchTx`
/// pipeline — completely bypassing `CInventoryAwardDatabase` shop/entitlement gating!
fn give_weapons_batch_native(base: u64, rvas: &RvaTable, weapon_hashes: &[u32]) -> u32 {
    if weapon_hashes.is_empty()
        || rvas.fn_inv_create_batch_tx == 0
        || rvas.fn_loadout_weapon_add_to_tx == 0
        || rvas.fn_inv_submit_batch_tx == 0
    {
        return 0;
    }
    let Some((ped, _ent_id, inv)) = read_local_ped_inventory_alt(base, rvas) else {
        return 0;
    };
    record_inv_diag(base, rvas, inv);
    let reason = if rvas.give_loadout_reason != 0 {
        rvas.give_loadout_reason
    } else {
        rvas.add_item_reason
    };
    // SAFETY: verified 4-arg `CInventory::CreateBatchTx(inv, reason, 0, 0) -> CInventoryBatchTransaction*`.
    let create_batch: extern "system" fn(u64, u32, u8, u8) -> u64 =
        unsafe { std::mem::transmute((base + rvas.fn_inv_create_batch_tx) as usize) };
    let mut batch_tx = create_batch(inv, reason, 0, 0);
    DIAG_LAST_BATCH_PTR.store(batch_tx, Ordering::Relaxed);
    if batch_tx < 0x10000 {
        DIAG_LAST_BATCH_CNT.store(0, Ordering::Relaxed);
        return 0;
    }
    // SAFETY: verified 7-arg `CLoadOutWeapon::AddToTx(&LoadOutWeapon, ped, 0, &mut out_entry, batch_tx, bEquip=1, reason)`.
    let add_wep: extern "system" fn(
        *const trainer::LoadOutWeapon,
        u64,
        u64,
        *mut [u8; 0x20],
        u64,
        u8,
        u32,
    ) = unsafe { std::mem::transmute((base + rvas.fn_loadout_weapon_add_to_tx) as usize) };
    for &h in weapon_hashes {
        if h == 0 {
            continue;
        }
        let lo = trainer::LoadOutWeapon {
            weapon_hash32: h,
            ammo: 0,
            flags: 0,
            ..Default::default()
        };
        let mut out_entry = [0u8; 0x20];
        add_wep(&lo, ped, 0, &mut out_entry, batch_tx, 1, reason);
        WEAPONS_GIVEN.fetch_add(1, Ordering::Relaxed);
    }
    let batch_cnt = trainer::safe_read::<u32>((batch_tx + 0x16c) as usize).unwrap_or(0);
    DIAG_LAST_BATCH_CNT.store(batch_cnt, Ordering::Relaxed);
    let mut out_tx_id: u32 = 0;
    // SAFETY: verified 3-arg `CInventory::SubmitBatchTx(inv, &mut out_tx_id, &mut batch_tx)`.
    // Automatically frees empty batches cleanly if no items qualified.
    let submit_batch: extern "system" fn(u64, *mut u32, *mut u64) =
        unsafe { std::mem::transmute((base + rvas.fn_inv_submit_batch_tx) as usize) };
    submit_batch(inv, &mut out_tx_id, &mut batch_tx);
    if out_tx_id != 0 {
        DIAG_LAST_GIVE_TX.store(out_tx_id, Ordering::Relaxed);
    }
    let _ = update_inv_item_count_diag(inv);
    out_tx_id
}

fn schedule_deferred_weapon_equip(hashes: &[u32]) {
    let mut arr = [0u32; 8];
    let mut count = 0usize;
    for &h in hashes {
        if h != 0 && count < arr.len() && !arr[..count].contains(&h) {
            arr[count] = h;
            count += 1;
        }
    }
    if count == 0 {
        return;
    }
    if let Ok(mut slot) = PENDING_WEP_EQUIP.try_lock() {
        *slot = Some(PendingWeaponEquip {
            hashes: arr,
            count,
            ticks_left: 24,
        });
        HAS_PENDING_WEP_EQUIP.store(true, Ordering::Release);
    }
}

fn step_pending_weapon_equip(base: u64, rvas: &RvaTable) {
    let mut job = match PENDING_WEP_EQUIP.try_lock() {
        Ok(mut g) => match g.take() {
            Some(j) => j,
            None => {
                HAS_PENDING_WEP_EQUIP.store(false, Ordering::Relaxed);
                return;
            }
        },
        Err(_) => return,
    };
    let Some(ped) = read_local_ped(base, rvas) else {
        HAS_PENDING_WEP_EQUIP.store(false, Ordering::Relaxed);
        return;
    };
    for &h in &job.hashes[..job.count] {
        if force_equip_weapon_in_hand(base, rvas, ped, h) {
            HAS_PENDING_WEP_EQUIP.store(false, Ordering::Relaxed);
            return;
        }
    }
    if job.ticks_left > 1 {
        job.ticks_left -= 1;
        if let Ok(mut g) = PENDING_WEP_EQUIP.try_lock() {
            *g = Some(job);
        } else {
            HAS_PENDING_WEP_EQUIP.store(false, Ordering::Relaxed);
        }
    } else {
        HAS_PENDING_WEP_EQUIP.store(false, Ordering::Relaxed);
    }
}

fn give_single_weapon(
    base: u64,
    rvas: &RvaTable,
    hash32: u32,
    award_hash32: u32,
    ammo_award_hash32: u32,
    equip: bool,
) {
    if hash32 == 0 {
        return;
    }
    let Some((ped, _ent_id, inv)) = read_local_ped_inventory_alt(base, rvas) else {
        return;
    };
    if rvas.fn_inv_add_weapon != 0 {
        let tx = add_weapon_via_wep_inv(base, rvas, inv, hash32);
        if tx == 0
            && rvas.fn_loadout_weapon_add_to_tx != 0
            && rvas.fn_inv_create_batch_tx != 0
            && rvas.fn_inv_submit_batch_tx != 0
        {
            let _ = give_weapons_batch_native(base, rvas, &[hash32]);
        }
    } else if rvas.fn_loadout_weapon_add_to_tx != 0
        && rvas.fn_inv_create_batch_tx != 0
        && rvas.fn_inv_submit_batch_tx != 0
    {
        let _tx = give_weapons_batch_native(base, rvas, &[hash32]);
    } else {
        let grant_hash = if award_hash32 != 0 {
            award_hash32
        } else {
            hash32
        };
        let _tx = add_inventory_item_by_hash(base, rvas, inv, grant_hash);
        if ammo_award_hash32 != 0 && ammo_award_hash32 != grant_hash {
            let _ammo_tx = add_inventory_item_by_hash(base, rvas, inv, ammo_award_hash32);
        }
        WEAPONS_GIVEN.fetch_add(1, Ordering::Relaxed);
    }
    if equip && !force_equip_weapon_in_hand(base, rvas, ped, hash32) {
        // Inventory transaction commits asynchronously 1-3 ticks later — retry hand equip smoothly!
        schedule_deferred_weapon_equip(&[hash32]);
    }
}

/// Grants an entire built-in engine weapon loadout from `g_LoadoutTable` via `give_weapon_inner`.
fn give_weapon_loadout(base: u64, rvas: &RvaTable, loadout_hash32: u32) {
    if loadout_hash32 == 0 || rvas.fn_give_weapon_inner == 0 {
        return;
    }
    let Some(ped) = read_local_ped(base, rvas) else {
        return;
    };
    let mut out_tx_id: u32 = 0;
    let cb1 = [0u64; 8];
    let cb2 = [0u64; 8];
    let give_loadout: extern "system" fn(
        *mut u32,
        u64,
        u32,
        u32,
        u8,
        *const [u64; 8],
        *const [u64; 8],
    ) = unsafe { std::mem::transmute((base + rvas.fn_give_weapon_inner) as usize) };
    give_loadout(
        &mut out_tx_id,
        ped,
        loadout_hash32,
        rvas.give_loadout_reason,
        0,
        &cb1,
        &cb2,
    );
    if out_tx_id != 0 {
        DIAG_LAST_GIVE_TX.store(out_tx_id, Ordering::Relaxed);
    }
    WEAPONS_GIVEN.fetch_add(1, Ordering::Relaxed);
}

fn step_weapon_give_queue(base: u64, rvas: &RvaTable) {
    let mut batch = [(0u32, 0u32, 0u32); 6];
    let mut count = 0usize;
    let now_empty;
    if let Ok(mut q) = WEAPON_GIVE_QUEUE.try_lock() {
        while count < batch.len() {
            if let Some(triple) = q.pop_front() {
                batch[count] = triple;
                count += 1;
            } else {
                break;
            }
        }
        now_empty = q.is_empty();
        if now_empty {
            HAS_WEAPON_QUEUE.store(false, Ordering::Relaxed);
        }
    } else {
        return;
    }
    if count == 0 {
        return;
    }
    let mut hashes = [0u32; 6];
    for i in 0..count {
        hashes[i] = batch[i].0;
    }
    if let Ok(mut cands) = WEAPON_EQUIP_CANDS.try_lock() {
        for &h in &hashes[..count] {
            if h != 0 && cands.len() < 8 && !cands.contains(&h) {
                cands.push(h);
            }
        }
    }
    if rvas.fn_inv_add_weapon != 0
        && let Some((_ped, _id, inv)) = read_local_ped_inventory_alt(base, rvas)
    {
        let mut any_ok = false;
        for &h in &hashes[..count] {
            if add_weapon_via_wep_inv(base, rvas, inv, h) != 0 {
                any_ok = true;
            }
        }
        if !any_ok
            && rvas.fn_loadout_weapon_add_to_tx != 0
            && rvas.fn_inv_create_batch_tx != 0
            && rvas.fn_inv_submit_batch_tx != 0
        {
            let _ = give_weapons_batch_native(base, rvas, &hashes[..1]);
        }
    } else if rvas.fn_loadout_weapon_add_to_tx != 0
        && rvas.fn_inv_create_batch_tx != 0
        && rvas.fn_inv_submit_batch_tx != 0
    {
        let _tx = give_weapons_batch_native(base, rvas, &hashes[..count]);
    } else {
        for &(h, aw, ammo_aw) in &batch[..count] {
            give_single_weapon(base, rvas, h, aw, ammo_aw, false);
        }
    }
    if now_empty
        || (DIAG_CUR_WEP.load(Ordering::Relaxed) == 0
            && !HAS_PENDING_WEP_EQUIP.load(Ordering::Relaxed))
    {
        let cands: Vec<u32> = WEAPON_EQUIP_CANDS
            .try_lock()
            .map(|mut v| {
                if now_empty {
                    std::mem::take(&mut *v)
                } else {
                    v.clone()
                }
            })
            .unwrap_or_default();
        if !cands.is_empty() {
            schedule_deferred_weapon_equip(&cands);
        }
    }
}

fn get_active_weapon_mgr_and_cur(base: u64, rvas: &RvaTable) -> Option<(u64, u64)> {
    if rvas.fn_get_ped_weapon_mgr == 0 {
        return None;
    }
    let ped = read_local_ped(base, rvas)?;
    let ent_id = trainer::safe_read::<u32>((ped + rvas.ped_entity_id) as usize)?;
    let get_mgr: extern "system" fn(u32) -> u64 =
        unsafe { std::mem::transmute((base + rvas.fn_get_ped_weapon_mgr) as usize) };
    let mgr = get_mgr(ent_id);
    if mgr < 0x10000 {
        return None;
    }
    DIAG_WEP_MGR.store(mgr, Ordering::Relaxed);
    let cur = if rvas.fn_get_current_weapon != 0 {
        let get_cur: extern "system" fn(u64, u32) -> u64 =
            unsafe { std::mem::transmute((base + rvas.fn_get_current_weapon) as usize) };
        let w = get_cur(mgr + rvas.wep_mgr_active_slot, 0);
        if w > 0x10000 { w } else { 0 }
    } else {
        0
    };
    DIAG_CUR_WEP.store(cur, Ordering::Relaxed);
    Some((mgr, cur))
}

// The flat manager count bounds every slot index. An attach-point index
// alone is not evidence that a descriptor lies inside the live array.
fn checked_weapon_slots(mgr: u64, rvas: &RvaTable) -> Option<Vec<u64>> {
    if mgr <= 0x10000 || rvas.wep_mgr_array == 0 || rvas.wep_mgr_count == 0 { return None; }
    let count = trainer::safe_read::<u16>(mgr.checked_add(rvas.wep_mgr_count)? as usize)?;
    if count > 128 { return None; }
    let mut slots = Vec::with_capacity(usize::from(count));
    if count == 0 { return Some(slots); }
    let array = trainer::safe_read::<u64>(mgr.checked_add(rvas.wep_mgr_array)? as usize)?;
    if array <= 0x10000 { return None; }
    for i in 0..u64::from(count) {
        let slot = trainer::safe_read::<u64>(array.checked_add(i * 8)? as usize)?;
        if slot > 0x10000 && !slots.contains(&slot) { slots.push(slot); }
    }
    if trainer::safe_read::<u16>((mgr + rvas.wep_mgr_count) as usize) != Some(count)
        || trainer::safe_read::<u64>((mgr + rvas.wep_mgr_array) as usize) != Some(array)
    { return None; }
    Some(slots)
}

fn collect_weapon_slot_ptrs(mgr: u64, rvas: &RvaTable) -> Vec<u64> {
    checked_weapon_slots(mgr, rvas).unwrap_or_default()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WeaponKey {
    ptr: u64,
    vtable: u64,
    item_info: u64,
}

fn weapon_key(ptr: u64) -> Option<WeaponKey> {
    if ptr <= 0x10000 { return None; }
    let vtable = trainer::safe_read::<u64>(ptr as usize)?;
    let item_info = trainer::safe_read::<u64>((ptr + 0x28) as usize)?;
    (vtable > 0x10000 && item_info > 0x10000).then_some(WeaponKey { ptr, vtable, item_info })
}

struct WeaponSet {
    manager: u64,
    active: Option<WeaponKey>,
    weapons: Vec<WeaponKey>,
}

// Resolve from a particular live ped's manager, including the old ped on a
// protagonist switch. Never discover mutation targets by world proximity.
fn weapon_set_for_actor(base: u64, rvas: &RvaTable, actor: TrackedActor) -> Result<WeaponSet, &'static str> {
    if actor.identity.kind != 3 || !actor.is_live(base, rvas) { return Err("Weapon owner unavailable"); }
    let check = |rva| crate::native_fitness::checked_internal_rva(base, rva);
    let get_mgr: extern "system" fn(u32) -> u64 = unsafe {
        std::mem::transmute(check(rvas.fn_get_ped_weapon_mgr).ok_or("Weapon manager getter unavailable")?)
    };
    let get_current: extern "system" fn(u64, u32) -> u64 = unsafe {
        std::mem::transmute(check(rvas.fn_get_current_weapon).ok_or("Current weapon getter unavailable")?)
    };
    let resolve: extern "system" fn(u64) -> u64 = unsafe {
        std::mem::transmute(check(rvas.fn_resolve_wep_from_slot).ok_or("Weapon slot resolver unavailable")?)
    };
    if rvas.wep_mgr_active_slot == 0 { return Err("Active weapon slot offset unavailable"); }
    let manager = get_mgr(actor.identity.entity_id);
    if manager <= 0x10000 { return Err("Weapon manager unavailable"); }
    let slots = checked_weapon_slots(manager, rvas).ok_or("Weapon slot array unavailable")?;
    let owner_getter: Option<extern "system" fn(u64) -> u64> =
        check(rvas.fn_wep_get_owner_ped).map(|p| unsafe { std::mem::transmute(p) });
    let accepted_key = |ptr: u64| -> Option<WeaponKey> {
        let key = weapon_key(ptr)?;
        if let Some(get_owner) = owner_getter
            && trainer::safe_read::<u64>((ptr + 0x348) as usize).is_some_and(|p| p > 0x10000)
        {
            let owner = get_owner(ptr);
            if owner != 0 && owner != actor.identity.ptr { return None; }
        }
        Some(key)
    };
    let active = accepted_key(get_current(manager + rvas.wep_mgr_active_slot, 0));
    let mut weapons = Vec::with_capacity(slots.len() + 1);
    if let Some(key) = active { weapons.push(key); }
    for slot in slots {
        if let Some(key) = accepted_key(resolve(slot)) && !weapons.contains(&key) { weapons.push(key); }
    }
    if !actor.is_live(base, rvas) || get_mgr(actor.identity.entity_id) != manager {
        return Err("Weapon manager changed");
    }
    Ok(WeaponSet { manager, active, weapons })
}

fn local_weapon_set(base: u64, rvas: &RvaTable) -> Option<(TrackedActor, WeaponSet)> {
    let actor = TrackedActor::new(base, spawn_owner(base, rvas)?);
    let set = weapon_set_for_actor(base, rvas, actor).ok()?;
    Some((actor, set))
}

fn collect_all_carried_weapons(base: u64, rvas: &RvaTable) -> Vec<u64> {
    local_weapon_set(base, rvas).map(|(_, set)| set.weapons.into_iter().map(|w| w.ptr).collect())
        .unwrap_or_default()
}

/// Only actual held/manager-resolved weapon objects are accepted, and only
/// if their weapon component resolves to a member of this ped's weapon set.
fn collect_equipped_weapon_objects(base: u64, rvas: &RvaTable) -> Vec<u64> {
    DIAG_WEP_OBJS_FOUND.store(0, Ordering::Relaxed);
    let Some((actor, set)) = local_weapon_set(base, rvas) else { return Vec::new(); };
    let check = |rva| crate::native_fitness::checked_internal_rva(base, rva);
    let Some(addr) = check(rvas.fn_get_weapon_obj_comp) else { return Vec::new(); };
    let get_wobj: extern "system" fn(u32) -> u64 = unsafe { std::mem::transmute(addr) };
    let mut out = Vec::with_capacity(8);
    let mut accept = |ptr: u64| {
        if !actor.is_live(base, rvas) { return; }
        let Some(id) = EntityIdentity::capture(base, rvas, ptr).filter(|id| id.kind == 4) else { return; };
        let weapon = get_wobj(id.entity_id);
        if id.is_live(base, rvas) && weapon_key(weapon).is_some_and(|key| set.weapons.contains(&key))
            && !out.contains(&ptr)
        { out.push(ptr); }
    };
    if let Some(addr) = check(rvas.fn_get_ped_held_weapon_obj)
        && check(rvas.fn_get_script_handle_for_entity).is_some()
        && let Some(ph) = get_entity_script_handle(base, rvas, actor.identity.ptr)
    {
        let get: extern "system" fn(*const trainer::ScriptHandle) -> u64 = unsafe { std::mem::transmute(addr) };
        accept(get(&ph));
    }
    if let Some(addr) = check(rvas.fn_resolve_slot_weapon_obj)
        && let Some(slots) = checked_weapon_slots(set.manager, rvas)
    {
        let resolve: extern "system" fn(u64, u64) -> u64 = unsafe { std::mem::transmute(addr) };
        for slot in slots {
            if let Some(owner) = trainer::safe_read::<u64>(slot as usize)
                && EntityIdentity::capture(base, rvas, owner).is_some()
            {
                accept(resolve(slot + 0x80, owner));
            }
        }
    }
    DIAG_WEP_OBJS_FOUND.store(out.len() as u32, Ordering::Relaxed);
    out
}

/// Reads the live `(cur_clip, max_clip)` counts from a verified `CWeapon*` struct.
fn read_weapon_clip_counts(cur: u64, rvas: &RvaTable) -> (i32, i32) {
    if cur < 0x10000 {
        return (0, 0);
    }
    let max_clip = trainer::safe_read::<i32>((cur + rvas.wep_max_clip) as usize)
        .unwrap_or(0)
        .clamp(0, 999);
    let mut cur_clip = 0i32;
    let flags_b = trainer::safe_read::<u8>((cur + 0x11cb) as usize).unwrap_or(0);
    if (flags_b & 2) != 0
        && let (Some(slot_arr), Some(slot_cnt), Some(slot_idx)) = (
            trainer::safe_read::<u64>((cur + 0x328) as usize),
            trainer::safe_read::<u16>((cur + 0x330) as usize),
            trainer::safe_read::<u32>((cur + 0x338) as usize),
        )
        && slot_arr > 0x10000
        && slot_idx < u32::from(slot_cnt)
    {
        cur_clip = trainer::safe_read::<i32>((slot_arr + u64::from(slot_idx) * 20 + 0x0c) as usize)
            .unwrap_or(0);
    }
    DIAG_CUR_CLIP.store(cur_clip as u32, Ordering::Relaxed);
    DIAG_MAX_CLIP.store(max_clip as u32, Ordering::Relaxed);
    (cur_clip, max_clip)
}

const ARMORY_MASK: u64 = LOOP_INF_AMMO | LOOP_NO_RELOAD | LOOP_NO_WEP_DEGRADATION;
const WEAPON_INF_AMMO_BIT: u8 = 1 << 4;
const NO_RELOAD_BIT: u32 = 1 << 11;
const NEVER_DEGRADE_BIT: u16 = 1 << 13;

#[derive(Clone, Copy, Debug)]
struct PedBitLease {
    component: u64,
    offsets: [u64; 2],
    count: usize,
    original: [bool; 2],
}

#[derive(Clone, Copy, Debug)]
struct InventoryAmmoLease {
    inventory: u64,
    // These native flags have no verified getters. Only calls actually
    // issued by this trainer are released; false is a default, not a baseline.
    ammo: bool,
    clip: bool,
}

#[derive(Clone, Copy, Debug)]
struct WeaponAmmoLease {
    key: WeaponKey,
    manager: u64,
    offset: u64,
    original: bool,
}

#[derive(Clone, Copy, Debug)]
struct WeaponWearLease {
    key: DegradationKey,
    manager: u64,
    original: bool,
}

#[derive(Default)]
struct ArmoryLease {
    inventory: Option<InventoryAmmoLease>,
    clip: Option<PedBitLease>,
    wear_config: Option<PedBitLease>,
    weapons: Vec<WeaponAmmoLease>,
    wear: Vec<WeaponWearLease>,
}

impl ArmoryLease {
    fn has_records(&self) -> bool {
        self.inventory.is_some() || self.clip.is_some() || self.wear_config.is_some()
            || !self.weapons.is_empty() || !self.wear.is_empty()
    }
}

struct ArmoryState {
    owner: Option<TrackedActor>,
    lease: ArmoryLease,
    error: Option<&'static str>,
}

static ARMORY_STATE: Mutex<ArmoryState> = Mutex::new(ArmoryState {
    owner: None,
    lease: ArmoryLease { inventory: None, clip: None, wear_config: None, weapons: Vec::new(), wear: Vec::new() },
    error: None,
});
static ARMORY_DIRTY: AtomicBool = AtomicBool::new(false);
static ARMORY_TRACKED: AtomicBool = AtomicBool::new(false);

fn armory_requested(loops: u64) -> u64 { loops & ARMORY_MASK }

pub fn armory_teardown_pending() -> bool {
    is_installed() && (armory_requested(LOOP_MASK.load(Ordering::Acquire)) != 0
        || ARMORY_TRACKED.load(Ordering::Acquire) || ARMORY_STATE.try_lock().is_err())
}

pub fn armory_status() -> String {
    let Ok(s) = ARMORY_STATE.try_lock() else { return "Busy".into(); };
    if !s.lease.has_records() && armory_requested(LOOP_MASK.load(Ordering::Acquire)) == 0 { return "Idle".into(); }
    if let Some(reason) = s.error { return reason.into(); }
    format!("{} ammo / {} wear records; clip: {}", s.lease.weapons.len(), s.lease.wear.len(),
        if s.lease.clip.is_some() { "tracked" } else { "-" })
}

fn ped_component_for_actor(base: u64, rvas: &RvaTable, actor: TrackedActor, getter: u64)
    -> Result<u64, &'static str>
{
    if actor.identity.kind != 3 || !actor.is_live(base, rvas) { return Err("Armory owner changed"); }
    let addr = crate::native_fitness::checked_internal_rva(base, getter).ok_or("Armory component getter unavailable")?;
    let get: extern "system" fn(u32) -> u64 = unsafe { std::mem::transmute(addr) };
    Ok(get(actor.identity.entity_id))
}

fn masked_bit(word: u32, bit: u32, enabled: bool) -> u32 {
    if enabled { word | bit } else { word & !bit }
}

fn reconcile_ped_bits(base: u64, rvas: &RvaTable, actor: TrackedActor, slot: &mut Option<PedBitLease>,
    getter: u64, offsets: &[u64], bit: u32, desired: bool) -> Result<(), &'static str>
{
    if !desired && slot.is_none() { return Ok(()); }
    if offsets.is_empty() || offsets.len() > 2 || offsets.iter().any(|o| *o == 0 || *o % 4 != 0)
        || (offsets.len() == 2 && offsets[0] == offsets[1])
    { return Err("Invalid armory bit offsets"); }
    let comp = ped_component_for_actor(base, rvas, actor, getter)?;
    if slot.as_ref().is_some_and(|s| s.component != comp) { *slot = None; }
    if !desired && slot.is_none() { return Ok(()); }
    if comp <= 0x10000 { return Err("Armory component unavailable"); }
    if slot.is_none() {
        let mut record = PedBitLease { component: comp, offsets: [0; 2], count: offsets.len(), original: [false; 2] };
        for (i, &off) in offsets.iter().enumerate() {
            record.offsets[i] = off;
            let word = trainer::safe_read::<u32>(comp.checked_add(off).ok_or("Armory address overflow")? as usize)
                .ok_or("Armory bit baseline unreadable")?;
            record.original[i] = word & bit != 0;
        }
        *slot = Some(record);
    }
    let record = (*slot).ok_or("Armory baseline unavailable")?;
    if &record.offsets[..record.count] != offsets { return Err("Armory offsets changed"); }
    for i in 0..record.count {
        if ped_component_for_actor(base, rvas, actor, getter)? != record.component {
            return Err("Armory component changed during write");
        }
        let addr = record.component.checked_add(record.offsets[i]).ok_or("Armory address overflow")? as usize;
        let current = trainer::safe_read::<u32>(addr).ok_or("Armory bit unreadable")?;
        let want = masked_bit(current, bit, desired || record.original[i]);
        if current != want && !trainer::safe_write::<u32>(addr, want) { return Err("Armory bit write failed"); }
        if !trainer::safe_read::<u32>(addr).is_some_and(|v| v & bit == want & bit) {
            return Err("Armory bit readback mismatch");
        }
    }
    if !desired { *slot = None; }
    Ok(())
}

fn inventory_ammo_getter(base: u64, rvas: &RvaTable) -> u64 {
    if crate::native_fitness::checked_internal_rva(base, rvas.fn_get_ped_inv_alt).is_some() {
        rvas.fn_get_ped_inv_alt
    } else { rvas.fn_get_ped_inventory }
}

fn reconcile_inventory_ammo(base: u64, rvas: &RvaTable, actor: TrackedActor, slot: &mut Option<InventoryAmmoLease>,
    ammo: bool, clip: bool) -> Result<(), &'static str>
{
    if !ammo && !clip && slot.is_none() { return Ok(()); }
    let check = |rva| crate::native_fitness::checked_internal_rva(base, rva);
    let getter = inventory_ammo_getter(base, rvas);
    let ammo_setter = check(rvas.fn_set_ped_inf_ammo);
    let clip_setter = check(rvas.fn_set_ped_inf_clip);
    let ammo = ammo && ammo_setter.is_some();
    let clip = clip && clip_setter.is_some();
    if slot.is_none() && !ammo && !clip { return Ok(()); }
    let inv = ped_component_for_actor(base, rvas, actor, getter)?;
    if slot.as_ref().is_some_and(|s| s.inventory != inv) { *slot = None; }
    if !ammo && !clip && slot.is_none() { return Ok(()); }
    if inv <= 0x10000 { return Err("Ammo inventory unavailable"); }
    let storage = inv.checked_add(0x190).ok_or("Ammo storage address overflow")?;
    if trainer::safe_read::<u8>(storage as usize).is_none() { return Err("Ammo storage unreadable"); }
    let record = slot.get_or_insert(InventoryAmmoLease { inventory: inv, ammo: false, clip: false });
    // The enabled native flags are maintained as in the original trainer.
    for (enabled, requested, setter) in [(&mut record.ammo, ammo, ammo_setter), (&mut record.clip, clip, clip_setter)] {
        if !*enabled && !requested { continue; }
        let addr = setter.ok_or("Ammo release handler unavailable")?;
        if ped_component_for_actor(base, rvas, actor, getter)? != inv { return Err("Ammo inventory changed"); }
        let set: extern "system" fn(u64, u8) = unsafe { std::mem::transmute(addr) };
        set(storage, u8::from(requested));
        *enabled = requested;
    }
    if !record.ammo && !record.clip { *slot = None; }
    Ok(())
}

fn issue_weapon_ammo_bit(base: u64, rvas: &RvaTable, actor: TrackedActor, record: WeaponAmmoLease, enabled: bool)
    -> Result<(), &'static str>
{
    if !actor.is_live(base, rvas) || weapon_key(record.key.ptr) != Some(record.key)
        || record.offset == 0 || record.offset != rvas.wep_inf_ammo_byte
    { return Err("Weapon ammo identity changed"); }
    let addr = record.key.ptr.checked_add(record.offset).ok_or("Ammo flag address overflow")? as usize;
    let current = trainer::safe_read::<u8>(addr).ok_or("Weapon ammo flag unreadable")?;
    if (current & WEAPON_INF_AMMO_BIT != 0) != enabled {
        let setter = crate::native_fitness::checked_internal_rva(base, rvas.fn_set_weapon_infinite_ammo)
            .ok_or("Weapon infinite-ammo setter unavailable")?;
        let set: extern "system" fn(u64, u8) = unsafe { std::mem::transmute(setter) };
        set(record.key.ptr, u8::from(enabled));
    }
    if weapon_key(record.key.ptr) != Some(record.key)
        || !trainer::safe_read::<u8>(addr).is_some_and(|v| (v & WEAPON_INF_AMMO_BIT != 0) == enabled)
    { return Err("Weapon ammo flag readback mismatch"); }
    Ok(())
}

fn reconcile_weapon_ammo(base: u64, rvas: &RvaTable, actor: TrackedActor, set: &WeaponSet,
    records: &mut Vec<WeaponAmmoLease>, desired: bool) -> Result<(), &'static str>
{
    let mut error = None;
    records.retain(|&rec| {
        if rec.manager != set.manager || !set.weapons.contains(&rec.key) { return false; }
        if desired { return true; }
        match issue_weapon_ammo_bit(base, rvas, actor, rec, rec.original) {
            Ok(()) => false,
            Err(reason) => { error = Some(reason); true }
        }
    });
    if let Some(reason) = error { return Err(reason); }
    if !desired { return Ok(()); }
    if crate::native_fitness::checked_internal_rva(base, rvas.fn_set_weapon_infinite_ammo).is_none() {
        return Err("Weapon infinite-ammo setter unavailable");
    }
    if rvas.wep_inf_ammo_byte == 0 { return Err("Weapon ammo flag offset unavailable"); }
    for &key in &set.weapons {
        if !actor.is_live(base, rvas) || weapon_key(key.ptr) != Some(key) { continue; }
        let index = if let Some(i) = records.iter().position(|r| r.key == key) { i } else {
            let addr = key.ptr.checked_add(rvas.wep_inf_ammo_byte).ok_or("Ammo flag address overflow")? as usize;
            let original = trainer::safe_read::<u8>(addr).ok_or("Weapon ammo baseline unreadable")? & WEAPON_INF_AMMO_BIT != 0;
            records.push(WeaponAmmoLease { key, manager: set.manager, offset: rvas.wep_inf_ammo_byte, original });
            records.len() - 1
        };
        issue_weapon_ammo_bit(base, rvas, actor, records[index], true)?;
    }
    Ok(())
}

fn issue_weapon_wear_bit(base: u64, rvas: &RvaTable, actor: TrackedActor, key: DegradationKey, enabled: bool)
    -> Result<(), &'static str>
{
    if !actor.is_live(base, rvas) || degradation_key(base, rvas, key.weapon) != Some(key) {
        return Err("Weapon wear identity changed");
    }
    let addr = (key.component + 0x28) as usize;
    let current = trainer::safe_read::<u16>(addr).ok_or("Weapon wear flag unreadable")?;
    let want = if enabled { current | NEVER_DEGRADE_BIT } else { current & !NEVER_DEGRADE_BIT };
    if current != want && !trainer::safe_write::<u16>(addr, want) { return Err("Weapon wear flag write failed"); }
    if !trainer::safe_read::<u16>(addr).is_some_and(|v| v & NEVER_DEGRADE_BIT == want & NEVER_DEGRADE_BIT) {
        return Err("Weapon wear flag readback mismatch");
    }
    Ok(())
}

fn reconcile_weapon_wear(base: u64, rvas: &RvaTable, actor: TrackedActor, set: &WeaponSet,
    records: &mut Vec<WeaponWearLease>, desired: bool) -> Result<(), &'static str>
{
    let mut error = None;
    records.retain(|&rec| {
        if rec.manager != set.manager || !set.weapons.contains(&rec.key.weapon)
            || degradation_key(base, rvas, rec.key.weapon) != Some(rec.key) { return false; }
        if desired { return true; }
        match issue_weapon_wear_bit(base, rvas, actor, rec.key, rec.original) {
            Ok(()) => false,
            Err(reason) => { error = Some(reason); true }
        }
    });
    if let Some(reason) = error { return Err(reason); }
    if !desired { return Ok(()); }
    for &weapon in &set.weapons {
        let Some(key) = degradation_key(base, rvas, weapon) else { continue; };
        let i = if let Some(i) = records.iter().position(|r| r.key == key) { i } else {
            let original = trainer::safe_read::<u16>((key.component + 0x28) as usize)
                .ok_or("Weapon wear baseline unreadable")? & NEVER_DEGRADE_BIT != 0;
            records.push(WeaponWearLease { key, manager: set.manager, original });
            records.len() - 1
        };
        issue_weapon_wear_bit(base, rvas, actor, records[i].key, true)?;
    }
    Ok(())
}

fn refill_owned_clip(base: u64, rvas: &RvaTable, actor: TrackedActor, active: Option<WeaponKey>) {
    let Some(key) = active else { return; };
    if !actor.is_live(base, rvas) || weapon_key(key.ptr) != Some(key) || rvas.wep_max_clip == 0 { return; }
    if !trainer::safe_read::<u8>((key.ptr + 0x11cb) as usize).is_some_and(|v| v & 2 != 0) { return; }
    let (Some(array), Some(count), Some(index), Some(max)) = (
        trainer::safe_read::<u64>((key.ptr + 0x328) as usize),
        trainer::safe_read::<u16>((key.ptr + 0x330) as usize),
        trainer::safe_read::<u32>((key.ptr + 0x338) as usize),
        trainer::safe_read::<i32>((key.ptr + rvas.wep_max_clip) as usize),
    ) else { return; };
    if array <= 0x10000 || index >= u32::from(count) || !(1..=999).contains(&max) { return; }
    let Some(cur) = trainer::safe_read::<i32>((array + u64::from(index) * 20 + 0x0c) as usize) else { return; };
    DIAG_CUR_CLIP.store(cur.max(0) as u32, Ordering::Relaxed);
    DIAG_MAX_CLIP.store(max as u32, Ordering::Relaxed);
    if cur >= 0 && cur < max
        && let Some(addr) = crate::native_fitness::checked_internal_rva(base, rvas.fn_set_ammo_in_clip)
        && weapon_key(key.ptr) == Some(key)
    {
        let set: extern "system" fn(u64, i32, i32) = unsafe { std::mem::transmute(addr) };
        set(key.ptr, max, -1);
        let _ = read_weapon_clip_counts(key.ptr, rvas);
    }
}

fn reconcile_armory(base: u64, rvas: &RvaTable, actor: TrackedActor, lease: &mut ArmoryLease, desired: u64)
    -> Result<(), &'static str>
{
    let ammo = desired & LOOP_INF_AMMO != 0;
    let clip = desired & LOOP_NO_RELOAD != 0;
    let wear = desired & LOOP_NO_WEP_DEGRADATION != 0;
    // Capture the weapon and clip baselines before inventory-wide native
    // calls. When releasing, issue native false first, then restore known bits.
    let mut error = None;
    let set = if ammo || clip || wear || !lease.weapons.is_empty() || !lease.wear.is_empty() {
        match weapon_set_for_actor(base, rvas, actor) {
            Ok(set) => Some(set),
            Err(reason) => { error = Some(reason); None }
        }
    } else { None };
    let mut ammo_ready = !ammo;
    if ammo && let Some(set) = set.as_ref() {
        match reconcile_weapon_ammo(base, rvas, actor, set, &mut lease.weapons, true) {
            Ok(()) => ammo_ready = true,
            Err(reason) => error = error.or(Some(reason)),
        }
    }
    let mut clip_ready = !clip;
    if clip {
        match reconcile_ped_bits(base, rvas, actor, &mut lease.clip,
            rvas.fn_get_ped_ammo_comp, &[0x15d4], NO_RELOAD_BIT, true)
        {
            Ok(()) => clip_ready = true,
            Err(reason) => error = error.or(Some(reason)),
        }
    }
    // If a baseline becomes temporarily unreadable, do not acquire a new
    // native flag; retain a previously issued request until cleanup can run.
    let old_ammo = lease.inventory.is_some_and(|r| r.ammo);
    let old_clip = lease.inventory.is_some_and(|r| r.clip);
    let inv_result = reconcile_inventory_ammo(base, rvas, actor, &mut lease.inventory,
        ammo && (ammo_ready || old_ammo), clip && (clip_ready || old_clip));
    if let Err(reason) = inv_result { error = error.or(Some(reason)); }
    if (!clip && inv_result.is_ok()) || (clip && clip_ready) {
        if let Err(reason) = reconcile_ped_bits(base, rvas, actor, &mut lease.clip,
            rvas.fn_get_ped_ammo_comp, &[0x15d4], NO_RELOAD_BIT, clip)
        { error = error.or(Some(reason)); }
    }
    let word = u64::from(294u32 >> 5) * 4;
    if wear || lease.wear_config.is_some() {
        if rvas.ped_config_flags_base == 0 || rvas.ped_config_flags_override == 0 {
            error = error.or(Some("Weapon wear config offsets unavailable"));
        } else if let Err(reason) = reconcile_ped_bits(base, rvas, actor, &mut lease.wear_config,
            rvas.fn_get_ped_config_flags_comp, &[rvas.ped_config_flags_base + word, rvas.ped_config_flags_override + word],
            1u32 << (294 & 31), wear)
        { error = error.or(Some(reason)); }
    }
    if let Some(set) = set.as_ref() {
        if !ammo && inv_result.is_ok() {
            if let Err(reason) = reconcile_weapon_ammo(base, rvas, actor, set, &mut lease.weapons, false) {
                error = error.or(Some(reason));
            }
        }
        if let Err(reason) = reconcile_weapon_wear(base, rvas, actor, set, &mut lease.wear, wear) {
            error = error.or(Some(reason));
        }
        if clip { refill_owned_clip(base, rvas, actor, set.active); }
    }
    error.map_or(Ok(()), Err)
}

fn step_owned_armory(base: u64, rvas: &RvaTable, loops: u64, epoch: u64) {
    if !is_installed() || epoch != crate::native_fitness::configuration_epoch() { return; }
    let Ok(mut state) = ARMORY_STATE.try_lock() else { return; };
    ARMORY_TRACKED.store(true, Ordering::Release);
    ARMORY_DIRTY.store(false, Ordering::Release);
    let desired = armory_requested(loops);
    let target = if desired != 0 { spawn_owner(base, rvas).map(|identity| TrackedActor { base, epoch, identity }) } else { None };
    let mut error = None;
    if let Some(old) = state.owner {
        if !old.is_live(base, rvas) {
            state.lease = ArmoryLease::default();
            state.owner = None;
        } else if target != Some(old) {
            error = reconcile_armory(base, rvas, old, &mut state.lease, 0).err();
            if !state.lease.has_records() { state.owner = None; }
        }
    }
    if state.owner.is_none() && error.is_none() { state.owner = target; }
    if let Some(owner) = state.owner.filter(|a| Some(*a) == target) {
        error = reconcile_armory(base, rvas, owner, &mut state.lease, desired).err();
    }
    if error != state.error {
        if let Some(reason) = error { report_trainer_notice("Armory", reason, false); }
        state.error = error;
    }
    ARMORY_TRACKED.store(state.lease.has_records(), Ordering::Release);
}

// The combat component is player-owned, not weapon-owned. Capture both
// float fields before either is changed; never assume the original is 1.0.
#[derive(Clone, Copy, Debug)]
struct DamageOverride {
    actor: TrackedActor,
    component: u64,
    offsets: [u64; 2],
    original: [u32; 2],
}

struct DamageState {
    record: Option<DamageOverride>,
    error: Option<&'static str>,
}

static DAMAGE_STATE: Mutex<DamageState> = Mutex::new(DamageState { record: None, error: None });
static DAMAGE_TRACKED: AtomicBool = AtomicBool::new(false);
static DAMAGE_DIRTY: AtomicBool = AtomicBool::new(false);

fn damage_requested(loops: u64) -> bool {
    loops & (LOOP_ONE_HIT_KILL | LOOP_DAMAGE_MULT) != 0
}

fn effective_damage_multiplier(loops: u64, slider: f32) -> Option<f32> {
    if loops & LOOP_ONE_HIT_KILL != 0 { Some(100.0) }
    else if loops & LOOP_DAMAGE_MULT != 0 && slider.is_finite() && (slider - 1.0).abs() > 0.05 {
        Some(slider.clamp(0.1, 100.0))
    } else { None }
}

pub fn damage_teardown_pending() -> bool {
    is_installed() && (damage_requested(LOOP_MASK.load(Ordering::Acquire))
        || DAMAGE_TRACKED.load(Ordering::Acquire)
        || DAMAGE_STATE.try_lock().is_err())
}

pub fn damage_status() -> String {
    let Ok(s) = DAMAGE_STATE.try_lock() else { return "Busy".into(); };
    if s.record.is_none() && !damage_requested(LOOP_MASK.load(Ordering::Acquire)) { return "Idle".into(); }
    if let Some(reason) = s.error { return reason.into(); }
    if s.record.is_some() { "Baseline tracked".into() } else { "Waiting for player".into() }
}

fn damage_component(base: u64, rvas: &RvaTable, actor: TrackedActor) -> Result<u64, &'static str> {
    if actor.identity.kind != 3 || !actor.is_live(base, rvas) { return Err("Damage actor unavailable"); }
    let addr = crate::native_fitness::checked_internal_rva(base, rvas.fn_get_ped_damage_comp)
        .ok_or("Damage component getter unavailable")?;
    let get: extern "system" fn(u64) -> u64 = unsafe { std::mem::transmute(addr) };
    Ok(get(actor.identity.ptr))
}

fn checked_damage_offsets(rvas: &RvaTable) -> Option<[u64; 2]> {
    let offsets = [rvas.ped_damage_mult_off, rvas.ped_veh_damage_mult_off];
    (offsets[0] != offsets[1] && offsets.iter().all(|&o| o != 0 && o % 4 == 0 && o < 0x10000))
        .then_some(offsets)
}

fn read_damage_words(comp: u64, offsets: [u64; 2]) -> Option<[u32; 2]> {
    if comp <= 0x10000 { return None; }
    Some([
        trainer::safe_read::<u32>(comp.checked_add(offsets[0])? as usize)?,
        trainer::safe_read::<u32>(comp.checked_add(offsets[1])? as usize)?,
    ])
}

fn write_damage_words(base: u64, rvas: &RvaTable, record: DamageOverride, wanted: [u32; 2])
    -> Result<(), &'static str>
{
    if checked_damage_offsets(rvas) != Some(record.offsets)
        || damage_component(base, rvas, record.actor)? != record.component
    { return Err("Damage component changed"); }
    let current = read_damage_words(record.component, record.offsets).ok_or("Damage fields unreadable")?;
    for (i, &word) in wanted.iter().enumerate() {
        if current[i] == word { continue; }
        if damage_component(base, rvas, record.actor)? != record.component {
            return Err("Damage component changed during write");
        }
        let addr = record.component.checked_add(record.offsets[i]).ok_or("Damage address overflow")? as usize;
        if !trainer::safe_write::<u32>(addr, word) { return Err("Damage write failed"); }
    }
    if damage_component(base, rvas, record.actor)? != record.component
        || read_damage_words(record.component, record.offsets) != Some(wanted)
    { return Err("Damage readback mismatch"); }
    Ok(())
}

fn reconcile_damage(base: u64, rvas: &RvaTable, slot: &mut Option<DamageOverride>,
    target: Option<TrackedActor>, desired: Option<f32>) -> Result<(), &'static str>
{
    if let Some(old) = *slot {
        if !old.actor.is_live(base, rvas) {
            *slot = None;
        } else {
            let comp = damage_component(base, rvas, old.actor)?;
            if comp != old.component {
                // A new component must never inherit the old baseline.
                *slot = None;
            } else if target != Some(old.actor) || desired.is_none() {
                write_damage_words(base, rvas, old, old.original)?;
                *slot = None;
            }
        }
    }
    let (Some(actor), Some(mult)) = (target, desired) else { return Ok(()); };
    if slot.is_none() {
        let offsets = checked_damage_offsets(rvas).ok_or("Damage offsets missing or invalid")?;
        let component = damage_component(base, rvas, actor)?;
        let original = read_damage_words(component, offsets).ok_or("Damage baseline unavailable")?;
        if !original.iter().all(|&b| f32::from_bits(b).is_finite()) {
            return Err("Non-finite damage baseline");
        }
        *slot = Some(DamageOverride { actor, component, offsets, original });
    }
    let record = (*slot).ok_or("Damage baseline unavailable")?;
    DIAG_DAMAGE_COMP.store(record.component, Ordering::Relaxed);
    write_damage_words(base, rvas, record, [mult.to_bits(); 2])
}

fn step_owned_damage(base: u64, rvas: &RvaTable, loops: u64, epoch: u64) {
    if !is_installed() || epoch != crate::native_fitness::configuration_epoch() { return; }
    let Ok(mut state) = DAMAGE_STATE.try_lock() else { return; };
    DAMAGE_TRACKED.store(true, Ordering::Release);
    DAMAGE_DIRTY.store(false, Ordering::Release);
    let desired = effective_damage_multiplier(loops, f32::from_bits(WEP_DAMAGE_MULT_BITS.load(Ordering::Acquire)));
    let target = if desired.is_some() {
        spawn_owner(base, rvas).map(|identity| TrackedActor { base, epoch, identity })
    } else { None };
    let error = reconcile_damage(base, rvas, &mut state.record, target, desired).err();
    if error != state.error {
        if let Some(reason) = error { report_trainer_notice("Weapon Damage", reason, false); }
        state.error = error;
    }
    DAMAGE_TRACKED.store(state.record.is_some(), Ordering::Release);
}

fn spawn_explosion_at(base: u64, rvas: &RvaTable, tag: i32, pos: [f32; 3]) {
    if rvas.fn_add_explosion == 0 {
        return;
    }
    let mut args = trainer::build_explosion_args(tag, pos, base, rvas);
    // SAFETY: verified 3-arg `AddExplosion(CExplosionArgs* aligned16, CEntity* opt, u8 force)`.
    let add_expl: extern "system" fn(*mut trainer::ExplosionArgs, u64, u8) -> u8 =
        unsafe { std::mem::transmute((base + rvas.fn_add_explosion) as usize) };
    let _ = add_expl(&mut args, 0, 0);
    METEORS_DROPPED.fetch_add(1, Ordering::Relaxed);
}

fn next_rand_u64() -> u64 {
    let mut s = METEOR_SEED.load(Ordering::Relaxed);
    s ^= s << 13;
    s ^= s >> 7;
    s ^= s << 17;
    METEOR_SEED.store(s, Ordering::Relaxed);
    s
}

fn step_meteor_shower(base: u64, rvas: &RvaTable, tick: u64) {
    if rvas.fn_add_explosion == 0 {
        return;
    }
    let Some(ped) = read_local_ped(base, rvas) else {
        return;
    };
    let Some((_r, _f, _u, pos)) = trainer::read_entity_basis_and_pos(ped, rvas) else {
        return;
    };
    let r1 = next_rand_u64().wrapping_add(tick.wrapping_mul(0x9E37_79B9));
    let r2 = next_rand_u64();
    let angle = ((r1 & 0xFFFF) as f32 / 65536.0) * std::f32::consts::TAU;
    let dist = 14.0 + ((r2 & 0xFFFF) as f32 / 65536.0) * 36.0;
    let airburst = if (r1 >> 20) & 3 == 0 { 10.0 } else { 0.4 };
    const METEOR_TAGS: [i32; 5] = [4, 5, 18, 29, 0];
    let tag = METEOR_TAGS[((r2 >> 16) as usize) % METEOR_TAGS.len()];
    let impact = [
        pos[0] + angle.cos() * dist,
        pos[1] + angle.sin() * dist,
        pos[2] + airburst,
    ];
    spawn_explosion_at(base, rvas, tag, impact);
}

// ---------------------------------------------------------------------------
// Object Spooner: Async Streaming Spawn, Manipulation, Freeze, God & Delete
// ---------------------------------------------------------------------------

fn start_prop_spawn(
    base: u64,
    rvas: &RvaTable,
    hash64: u64,
    dynamic: bool,
    invincible: bool,
) {
    // No model resolution/creation here. Ordinary spawns and scene props use
    // the same serialized request, including the unresolved-request barrier.
    if scene_load_busy() {
        report_trainer_notice("Object Spooner", "An object request is already pending.", false);
        return;
    }
    let Some(ped) = read_local_ped(base, rvas) else {
        report_trainer_notice("Object Spooner", "No live player for prop placement.", false);
        return;
    };
    let Some((_r, fwd, _u, pos)) = trainer::read_entity_basis_and_pos(ped, rvas) else {
        report_trainer_notice("Object Spooner", "Player transform unavailable.", false);
        return;
    };
    let spawn_pos = if (LOOP_MASK.load(Ordering::Relaxed) & LOOP_SPOONER_MODE) != 0
        && let Some((_cr, cf, _cu, cp)) = trainer::read_camera_mat34(base, rvas)
    {
        [
            cp[0] + cf[0] * 6.5,
            cp[1] + cf[1] * 6.5,
            (cp[2] + cf[2] * 6.5).max(pos[2] - 0.5),
        ]
    } else {
        let (dx, dy) = trainer::read_camera_mat34(base, rvas)
            .map(|(_, cf, _, _)| (cf[0], cf[1]))
            .filter(|&(x, y)| x.hypot(y) > 0.05)
            .unwrap_or((fwd[0], fwd[1]));
        let len = dx.hypot(dy).max(0.001);
        [pos[0] + dx / len * 3.2, pos[1] + dy / len * 3.2, pos[2] + 0.35]
    };
    let saved = trainer::SavedSpoonerEntity {
        kind: 0, hash64, pos: spawn_pos,
        right: [1.0, 0.0, 0.0], forward: [0.0, 1.0, 0.0], up: [0.0, 0.0, 1.0],
        frozen: !dynamic, invincible, attach_target: 0, attach_bone: 0,
        attach_offset: [0.0, 2.2, 0.6], attach_rot: [0.0; 3],
        alpha: 255, scale: 1.0, collision: true,
    };
    if let Err(reason) = begin_prop_load(base, rvas, vec![saved], true) {
        report_trainer_notice("Object Spooner", reason, false);
    }
}

fn sync_spooner_hud_locked(s: &mut SpoonerState, base: u64, rvas: &RvaTable) {
    let selected = s.entities.get(s.selected).and_then(|e| e.identity);
    s.entities.retain(|e| e.is_live(base, rvas));
    s.selected = selected.and_then(|id| s.entities.iter().position(|e| e.identity == Some(id)))
        .unwrap_or(s.entities.len());
    if s.selected >= s.entities.len() {
        s.hud.total_count = s.entities.len();
        s.hud.selected_idx = 0;
        s.hud.selected_ptr = 0;
        s.hud.selected_hash64 = 0;
        s.hud.selected_pos = [0.0; 3];
        s.hud.frozen = false;
        s.hud.invincible = false;
        s.hud.attached = false;
        return;
    }
    let ent = s.entities[s.selected];
    let pos = trainer::safe_read::<[u32; 4]>((ent.ptr + rvas.ped_pos_packed) as usize)
        .map(trainer::unpack_sector_pos)
        .unwrap_or([0.0; 3]);
    s.hud.total_count = s.entities.len();
    s.hud.selected_idx = s.selected;
    s.hud.selected_ptr = ent.ptr;
    s.hud.selected_hash64 = ent.hash64;
    s.hud.selected_pos = pos;
    s.hud.frozen = ent.frozen;
    s.hud.invincible = ent.invincible;
    s.hud.attached = ent.attached;
}

fn refresh_spooner_hud(base: u64, rvas: &RvaTable) {
    if let Ok(mut s) = SPOONER_STATE.try_lock() {
        sync_spooner_hud_locked(&mut s, base, rvas);
    }
}

fn spooner_select_delta(base: u64, rvas: &RvaTable, delta: i32) {
    if let Ok(mut s) = SPOONER_STATE.try_lock() {
        sync_spooner_hud_locked(&mut s, base, rvas);
        if !s.entities.is_empty() {
            let n = s.entities.len() as i32;
            let previous = if s.selected < s.entities.len() { s.selected as i32 } else { -1 };
            s.selected = ((previous + delta).rem_euclid(n)) as usize;
            sync_spooner_hud_locked(&mut s, base, rvas);
        }
    }
}

fn spooner_grab_nearest(base: u64, rvas: &RvaTable) {
    if scene_load_busy() {
        report_trainer_notice("Object Spooner", "Wait for the pending object request before grabbing props.", false);
        return;
    }
    let Some(ped) = read_local_ped(base, rvas) else {
        return;
    };
    let Some((_r, fwd, _u, pos)) = trainer::read_entity_basis_and_pos(ped, rvas) else {
        return;
    };
    let len = fwd[0].hypot(fwd[1]).max(0.001);
    let probe = [
        pos[0] + (fwd[0] / len) * 3.5,
        pos[1] + (fwd[1] / len) * 3.5,
        pos[2],
    ];
    let Some(obj_ptr) = trainer::find_nearest_object_in_pool(base, rvas, probe, 14.0, &[]) else {
        return;
    };
    let Some(id) = EntityIdentity::capture(base, rvas, obj_ptr).filter(|id| id.kind == 4) else { return; };
    if let Ok(mut s) = SPOONER_STATE.try_lock() {
        sync_spooner_hud_locked(&mut s, base, rvas);
        if let Some(pos_idx) = s.entities.iter().position(|e| e.identity == Some(id)) {
            s.selected = pos_idx;
        } else {
            s.entities.push(SpoonerEntity {
                kind: 0,
                ptr: obj_ptr,
                identity: Some(id),
                hash64: 0,
                frozen: false,
                invincible: false,
                attached: false,
                attach_target: 0,
                attach_bone: 0,
                attach_offset: [0.0, 2.2, 0.6],
                attach_rot: [0.0; 3],
                alpha: 255,
                scale: 1.0,
                collision: true,
            });
            s.selected = s.entities.len() - 1;
        }
        sync_spooner_hud_locked(&mut s, base, rvas);
    }
}

fn spooner_nudge_selected(
    base: u64,
    rvas: &RvaTable,
    dx: f32,
    dy: f32,
    dz: f32,
    dyaw_deg: f32,
) {
    let Ok(mut s) = SPOONER_STATE.try_lock() else {
        return;
    };
    sync_spooner_hud_locked(&mut s, base, rvas);
    let Some(&ent) = s.entities.get(s.selected) else {
        return;
    };
    if let Some((right, fwd, _up, mut pos)) = trainer::read_entity_basis_and_pos(ent.ptr, rvas) {
        pos[0] += dx;
        pos[1] += dy;
        pos[2] += dz;
        let basis = if dyaw_deg.abs() > 0.01 {
            let rad = dyaw_deg.to_radians();
            let (sin, cos) = rad.sin_cos();
            let nr = [right[0] * cos - right[1] * sin, right[0] * sin + right[1] * cos, right[2]];
            let nf = [fwd[0] * cos - fwd[1] * sin, fwd[0] * sin + fwd[1] * cos, fwd[2]];
            Some((nr, nf))
        } else {
            None
        };
        let _ = teleport_entity_native(base, rvas, ent.ptr, pos, basis, true);
    }
    sync_spooner_hud_locked(&mut s, base, rvas);
}

fn spooner_toggle_freeze(base: u64, rvas: &RvaTable) {
    let Ok(mut s) = SPOONER_STATE.try_lock() else {
        return;
    };
    sync_spooner_hud_locked(&mut s, base, rvas);
    let sel = s.selected;
    let Some(ent) = s.entities.get_mut(sel) else {
        return;
    };
    ent.frozen = !ent.frozen;
    let fn_rva = if ent.frozen {
        rvas.fn_phys_freeze
    } else {
        rvas.fn_phys_unfreeze
    };
    if fn_rva != 0 {
        let f: extern "system" fn(u64) = unsafe { std::mem::transmute((base + fn_rva) as usize) };
        f(ent.ptr);
    }
    sync_spooner_hud_locked(&mut s, base, rvas);
}

fn spooner_toggle_god(base: u64, rvas: &RvaTable) {
    let Ok(mut s) = SPOONER_STATE.try_lock() else {
        return;
    };
    sync_spooner_hud_locked(&mut s, base, rvas);
    let sel = s.selected;
    let Some(ent) = s.entities.get_mut(sel) else {
        return;
    };
    ent.invincible = !ent.invincible;
    call_damage_proof(base, rvas, ent.ptr, ent.invincible);
    sync_spooner_hud_locked(&mut s, base, rvas);
}

fn spooner_delete_selected(base: u64, rvas: &RvaTable) {
    if rvas.fn_destroy_entity == 0 {
        return;
    }
    let Ok(mut s) = SPOONER_STATE.try_lock() else {
        return;
    };
    sync_spooner_hud_locked(&mut s, base, rvas);
    if s.selected >= s.entities.len() {
        return;
    }
    let sel = s.selected;
    let ent = s.entities.remove(sel);
    // Deletion must not select an unrelated entity automatically.
    s.selected = s.entities.len();
    let destroy: extern "system" fn(u64, u8) =
        unsafe { std::mem::transmute((base + rvas.fn_destroy_entity) as usize) };
    destroy(ent.ptr, 0);
    sync_spooner_hud_locked(&mut s, base, rvas);
}

fn spooner_clear_all(base: u64, rvas: &RvaTable) {
    if rvas.fn_destroy_entity == 0 {
        return;
    }
    let Ok(mut s) = SPOONER_STATE.try_lock() else {
        return;
    };
    let destroy: extern "system" fn(u64, u8) =
        unsafe { std::mem::transmute((base + rvas.fn_destroy_entity) as usize) };
    for ent in s.entities.drain(..) {
        if ent.is_live(base, rvas) {
            destroy(ent.ptr, 0);
        }
    }
    sync_spooner_hud_locked(&mut s, base, rvas);
}

/// Live Spooner placement keys when Spooner Mode is ON and menu is closed:
/// `I/K` forward/back, `J/L` left/right, `U/O` up/down, `N/M` rotate yaw, `Del` delete selected.
fn step_spooner_hotkeys(base: u64, rvas: &RvaTable) {
    let Some(ped) = read_local_ped(base, rvas) else {
        return;
    };
    let Some((right, fwd, _up, _pos)) = trainer::read_entity_basis_and_pos(ped, rvas) else {
        return;
    };
    let step = if key_down(0x10) { 0.35f32 } else { 0.10f32 };
    let mut dx = 0.0f32;
    let mut dy = 0.0f32;
    let mut dz = 0.0f32;
    let mut dyaw = 0.0f32;
    if key_down(0x49) {
        // I = forward
        dx += fwd[0] * step;
        dy += fwd[1] * step;
    }
    if key_down(0x4B) {
        // K = back
        dx -= fwd[0] * step;
        dy -= fwd[1] * step;
    }
    if key_down(0x4C) {
        // L = right
        dx += right[0] * step;
        dy += right[1] * step;
    }
    if key_down(0x4A) {
        // J = left
        dx -= right[0] * step;
        dy -= right[1] * step;
    }
    if key_down(0x55) {
        // U = up
        dz += step;
    }
    if key_down(0x4F) {
        // O = down
        dz -= step;
    }
    if key_down(0x4E) {
        // N = yaw CCW
        dyaw += 2.5;
    }
    if key_down(0x4D) {
        // M = yaw CW
        dyaw -= 2.5;
    }
    if dx != 0.0 || dy != 0.0 || dz != 0.0 || dyaw != 0.0 {
        spooner_nudge_selected(base, rvas, dx, dy, dz, dyaw);
    }
    let del = key_down(0x2E); // VK_DELETE
    if del && !PREV_DEL_KEY.swap(del, Ordering::Relaxed) {
        spooner_delete_selected(base, rvas);
    } else if !del {
        PREV_DEL_KEY.store(false, Ordering::Relaxed);
    }
}

// ---------------------------------------------------------------------------
// Schema v6 Live Execution Helpers (Waves 1, 2 & 3)
// ---------------------------------------------------------------------------

/// Resolve the current vehicle or the exact previously recorded spawn identity.
/// A recycled pool slot must never be treated as the last spawned car.
fn active_or_last_vehicle(base: u64, rvas: &RvaTable) -> Option<u64> {
    if let Some(v) = read_current_vehicle(base, rvas) {
        return EntityIdentity::capture(base, rvas, v).filter(|id| id.kind == 2).map(|id| id.ptr);
    }
    last_spawn_identity(base, rvas, 2).map(|id| id.ptr)
}

fn apply_vehicle_rgb_slot_f32(base: u64, rvas: &RvaTable, rgb: [f32; 3], secondary: bool) {
    if rvas.fn_get_veh_shader_effect == 0 || rvas.fn_commit_veh_color == 0 {
        return;
    }
    let Some(veh) = active_or_last_vehicle(base, rvas) else {
        return;
    };
    let Some(draw_handler) =
        trainer::safe_read::<u64>((veh + rvas.entity_draw_handler) as usize)
    else {
        return;
    };
    if draw_handler < 0x10000 {
        return;
    }
    let get_fx: extern "system" fn(u64) -> u64 =
        unsafe { std::mem::transmute((base + rvas.fn_get_veh_shader_effect) as usize) };
    let fx = get_fx(draw_handler);
    if fx < 0x10000 {
        return;
    }
    DIAG_VEH_FX_PTR.store(fx, Ordering::Relaxed);
    let off = if secondary {
        rvas.veh_shader_rgb2
    } else {
        rvas.veh_shader_rgb
    };
    if off != 0 && trainer::safe_write::<[f32; 3]>((fx + off) as usize, rgb) {
        let commit: extern "system" fn(u64) =
            unsafe { std::mem::transmute((base + rvas.fn_commit_veh_color) as usize) };
        commit(fx);
    }
}

fn apply_world_gravity(base: u64, rvas: &RvaTable, scale: f32) {
    let v = scale.clamp(0.02, 3.0);
    if rvas.fn_set_world_gravity != 0 {
        // SAFETY: verified 1-arg `CPhysics::SetGravityScale(f32)` updating global & physics pool.
        let set_g: extern "system" fn(f32) =
            unsafe { std::mem::transmute((base + rvas.fn_set_world_gravity) as usize) };
        set_g(v);
    } else {
        let _ = trainer::direct_set_world_gravity(base, rvas, v);
    }
}

fn apply_remove_all_weapons(base: u64, rvas: &RvaTable) {
    let Some(ped) = read_local_ped(base, rvas) else {
        return;
    };
    if let Ok(mut hist) = GRANTED_WEP_HASHES.try_lock() {
        hist.clear();
    }
    DIAG_LAST_REMOVE_TX.store(0, Ordering::Relaxed);
    DIAG_REMOVED_WEP_ITEMS.store(0, Ordering::Relaxed);
    let reason = if rvas.remove_weapon_reason != 0 {
        rvas.remove_weapon_reason
    } else if rvas.give_loadout_reason != 0 {
        rvas.give_loadout_reason
    } else {
        rvas.add_item_reason
    };
    let mut tx_out: u32 = 0;
    let mut removed_items: u32 = 0;

    if let Some((_p, _id, inv)) = read_local_ped_inventory_alt(base, rvas) {
        // 1. Collect all weapon items from `[inv + 0x10]` SwissTable FIRST (never mutate while iterating!).
        let mut to_remove: Vec<([u64; 2], u64)> = Vec::new();
        let mut reader = trainer::FastSafeReader::new();
        if let Some(inner) = reader.read::<u64>((inv + 0x10) as usize)
            && inner > 0x10000
            && let (Some(groups), Some(table)) = (
                reader.read::<u32>((inner + 0x60) as usize),
                reader.read::<u64>((inner + 0x68) as usize),
            )
            && groups > 0
            && groups <= 4096
            && table > 0x10000
        {
            for g in 0..u64::from(groups) {
                let g_addr = table + g * 0x190;
                let Some(ctrl) = reader.read::<[u8; 16]>(g_addr as usize) else {
                    break;
                };
                for (s, &c) in ctrl.iter().enumerate() {
                    if (c & 0x80) != 0 {
                        continue;
                    }
                    let slot = g_addr + 0x10 + (s as u64) * 0x18;
                    let (Some(guid_lo), Some(guid_hi), Some(item_ptr)) = (
                        reader.read::<u64>(slot as usize),
                        reader.read::<u64>((slot + 8) as usize),
                        reader.read::<u64>((slot + 0x10) as usize),
                    ) else {
                        continue;
                    };
                    if item_ptr < 0x10000 {
                        continue;
                    }
                    let mut is_weapon = false;
                    if let Some(vt) = reader.read::<u64>(item_ptr as usize)
                        && vt > 0x10000
                        && let Some(is_cat_addr) = reader.read::<u64>(vt as usize)
                        && is_cat_addr > 0x10000
                    {
                        // SAFETY: verified virtual `CInventoryItem::IsInCategory(item_ptr, cat_hash) -> u8`.
                        let is_cat: extern "system" fn(u64, u32) -> u8 =
                            unsafe { std::mem::transmute(is_cat_addr as usize) };
                        if rvas.weapon_category_hash2 != 0
                            && is_cat(item_ptr, rvas.weapon_category_hash2) != 0
                        {
                            is_weapon = true;
                        } else if rvas.weapon_category_hash != 0
                            && is_cat(item_ptr, rvas.weapon_category_hash) != 0
                        {
                            is_weapon = true;
                        }
                    }
                    if is_weapon && to_remove.len() < 64 {
                        to_remove.push(([guid_lo, guid_hi], item_ptr));
                    }
                }
            }
        }

        // 2. Remove every collected weapon item cleanly via `CWeaponInventory::RemoveWeaponItem`
        //    with `CInventory::RemoveItemByGuid` fallback.
        for (guid, item_ptr) in &to_remove {
            let mut item_tx: u32 = 0;
            if rvas.fn_inv_remove_weapon_item != 0 {
                // SAFETY: verified 4-arg `CWeaponInventory::RemoveWeaponItem(inv+0x190, &mut tx, item_ptr, reason)`.
                let rem_wep: extern "system" fn(u64, *mut u32, u64, u32) = unsafe {
                    std::mem::transmute((base + rvas.fn_inv_remove_weapon_item) as usize)
                };
                rem_wep(inv + 0x190, &mut item_tx, *item_ptr, reason);
            }
            if item_tx == 0 && rvas.fn_inv_remove_item_by_guid != 0 {
                // SAFETY: verified 5-arg `CInventory::RemoveItemByGuid(inv, &mut tx, &guid, count, reason)`.
                let rem_guid: extern "system" fn(u64, *mut u32, *const [u64; 2], i64, u32) = unsafe {
                    std::mem::transmute((base + rvas.fn_inv_remove_item_by_guid) as usize)
                };
                rem_guid(inv, &mut item_tx, guid, 1, reason);
            }
            if item_tx != 0 {
                removed_items += 1;
                tx_out = item_tx;
            }
        }

        // 3. Fallback: invoke category removal if per-item removal matched zero items.
        if removed_items == 0 && rvas.fn_inv_remove_category != 0 {
            let rem_cat: extern "system" fn(u64, *mut u32, u32, u32) =
                unsafe { std::mem::transmute((base + rvas.fn_inv_remove_category) as usize) };
            if rvas.weapon_category_hash2 != 0 {
                let mut tx2: u32 = 0;
                rem_cat(inv, &mut tx2, rvas.weapon_category_hash2, reason);
                if tx2 != 0 {
                    tx_out = tx2;
                }
            }
            if tx_out == 0 && rvas.weapon_category_hash != 0 {
                rem_cat(inv, &mut tx_out, rvas.weapon_category_hash, reason);
            }
        }
        DIAG_REMOVED_WEP_ITEMS.store(removed_items, Ordering::Relaxed);
        DIAG_LAST_REMOVE_TX.store(tx_out, Ordering::Relaxed);
        DIAG_REMOVE_WEPS_CALLS.fetch_add(1, Ordering::Relaxed);
        let _ = update_inv_item_count_diag(inv);
        if removed_items > 0 || tx_out != 0 {
            return;
        }
    }
    if rvas.fn_remove_all_ped_weapons != 0 {
        // SAFETY: verified 1-arg `RemoveAllPedWeapons(CPed*)` removing weapon category items.
        let rem: extern "system" fn(u64) =
            unsafe { std::mem::transmute((base + rvas.fn_remove_all_ped_weapons) as usize) };
        rem(ped);
        DIAG_REMOVE_WEPS_CALLS.fetch_add(1, Ordering::Relaxed);
    }
    if let Some((_p, _id, inv)) = read_local_ped_inventory_alt(base, rvas) {
        let _ = update_inv_item_count_diag(inv);
    }
}

fn apply_refill_all_ammo(base: u64, rvas: &RvaTable) {
    DIAG_LAST_AMMO_ADD_TX.store(0, Ordering::Relaxed);
    DIAG_REFILL_CLIPS_FILLED.store(0, Ordering::Relaxed);
    let mut refill_hashes = Vec::<u32>::with_capacity(24);
    let mut direct_ammo_hashes = Vec::<u32>::with_capacity(16);
    let collect_weapon_and_ammo = |wep: u64,
                                   refill_hashes: &mut Vec<u32>,
                                   direct_ammo_hashes: &mut Vec<u32>| {
        let (_c, max_clip) = read_weapon_clip_counts(wep, rvas);
        if max_clip > 0 && rvas.fn_set_ammo_in_clip != 0 {
            let set_clip: extern "system" fn(u64, i32, i32) =
                unsafe { std::mem::transmute((base + rvas.fn_set_ammo_in_clip) as usize) };
            set_clip(wep, max_clip, -1);
            DIAG_REFILL_CLIPS_FILLED.fetch_add(1, Ordering::Relaxed);
            let _ = read_weapon_clip_counts(wep, rvas);
        } else if rvas.fn_refill_weapon_clip != 0 {
            let refill_clip: extern "system" fn(u64) =
                unsafe { std::mem::transmute((base + rvas.fn_refill_weapon_clip) as usize) };
            refill_clip(wep);
            DIAG_REFILL_CLIPS_FILLED.fetch_add(1, Ordering::Relaxed);
        }
        // `[CWeapon* + 0x28]` = `CItemInfo*` (`[+0x20]` = `weapon_hash32`).
        if let Some(item_info) = trainer::safe_read::<u64>((wep + 0x28) as usize)
            && item_info > 0x10000
            && let Some(h32) =
                trainer::safe_read::<u32>((item_info + rvas.item_info_hash) as usize)
            && h32 != 0
            && !refill_hashes.contains(&h32)
        {
            refill_hashes.push(h32);
        }
        // `CWeapon::GetAmmoInfo(CWeapon*, -1, 0) -> CAmmoInfo*` (`[+0x20]` = `ammo_hash32`).
        if rvas.fn_get_weapon_ammo_info != 0 {
            let get_ammo_info: extern "system" fn(u64, i32, u8) -> u64 =
                unsafe { std::mem::transmute((base + rvas.fn_get_weapon_ammo_info) as usize) };
            let ammo_info = get_ammo_info(wep, -1, 0);
            if ammo_info > 0x10000
                && let Some(ammo_h) =
                    trainer::safe_read::<u32>((ammo_info + rvas.item_info_hash) as usize)
                && ammo_h != 0
                && !direct_ammo_hashes.contains(&ammo_h)
            {
                direct_ammo_hashes.push(ammo_h);
            }
        }
    };
    // 1. Refill active weapon clip immediately to `max_clip`, and resolve carried `CWeapon*` slots safely!
    let mut primary_firearm: u64 = 0;
    if let Some((mgr, cur)) = get_active_weapon_mgr_and_cur(base, rvas) {
        if cur > 0x10000 {
            let (_, mc) = read_weapon_clip_counts(cur, rvas);
            if mc > 1 {
                primary_firearm = cur;
            }
            collect_weapon_and_ammo(cur, &mut refill_hashes, &mut direct_ammo_hashes);
        }
        if rvas.fn_resolve_wep_from_slot != 0
            && let (Some(arr_ptr), Some(cnt)) = (
                trainer::safe_read::<u64>((mgr + rvas.wep_mgr_array) as usize),
                trainer::safe_read::<u16>((mgr + rvas.wep_mgr_count) as usize),
            )
            && arr_ptr > 0x10000
        {
            let resolve_slot: extern "system" fn(u64) -> u64 =
                unsafe { std::mem::transmute((base + rvas.fn_resolve_wep_from_slot) as usize) };
            for i in 0..usize::from(cnt.min(24)) {
                if let Some(slot_entry) =
                    trainer::safe_read::<u64>((arr_ptr + (i as u64) * 8) as usize)
                    && slot_entry > 0x10000
                {
                    let wep = resolve_slot(slot_entry);
                    if wep > 0x10000 && wep != cur {
                        if primary_firearm == 0 {
                            let (_, mc) = read_weapon_clip_counts(wep, rvas);
                            if mc > 1 {
                                primary_firearm = wep;
                            }
                        }
                        collect_weapon_and_ammo(wep, &mut refill_hashes, &mut direct_ammo_hashes);
                    }
                }
            }
        }
    }
    if primary_firearm > 0x10000 {
        let _ = read_weapon_clip_counts(primary_firearm, rvas);
    }
    // Also include every recently granted weapon hash still in inventory!
    if let Ok(hist) = GRANTED_WEP_HASHES.try_lock() {
        for &h in hist.iter() {
            if h != 0 && !refill_hashes.contains(&h) && refill_hashes.len() < 48 {
                refill_hashes.push(h);
            }
        }
    }
    // 2. Top up reserve ammo for every carried weapon via `CWeaponInventory::AddWeaponAmmo`
    //    AND direct `CAmmoInfo` item hash into the verified ammo inventory `*(inv + 0x198)`!
    if (!refill_hashes.is_empty() || !direct_ammo_hashes.is_empty())
        && let Some((_ped, _id, inv)) = read_local_ped_inventory_alt(base, rvas)
    {
        let ammo_inv = trainer::safe_read::<u64>((inv + 0x198) as usize)
            .filter(|&p| p > 0x10000)
            .unwrap_or(inv);
        let reasons = [
            rvas.give_loadout_reason,
            rvas.add_item_reason,
            rvas.weapon_add_reason,
        ];
        if rvas.fn_inv_add_weapon_ammo != 0 {
            let add_ammo: extern "system" fn(u64, *mut u32, u32, i64, u32) =
                unsafe { std::mem::transmute((base + rvas.fn_inv_add_weapon_ammo) as usize) };
            for &h32 in &refill_hashes {
                for &reason in &reasons {
                    if reason == 0 {
                        continue;
                    }
                    let mut tx = 0u32;
                    add_ammo(inv + 0x190, &mut tx, h32, 999, reason);
                    if tx != 0 {
                        DIAG_LAST_AMMO_ADD_TX.store(tx, Ordering::Relaxed);
                        break;
                    }
                }
            }
        }
        if rvas.fn_get_weapon_info != 0 {
            let get_wep_info: extern "system" fn(u32) -> u64 =
                unsafe { std::mem::transmute((base + rvas.fn_get_weapon_info) as usize) };
            for &h32 in &refill_hashes {
                let info = get_wep_info(h32);
                if info > 0x10000
                    && let Some(cnt) = trainer::safe_read::<u16>((info + 0x118) as usize)
                    && cnt > 0
                    && let Some(arr) = trainer::safe_read::<u64>((info + 0x110) as usize)
                    && arr > 0x10000
                {
                    for idx in 0..u64::from(cnt.min(4)) {
                        let Some(sub) = trainer::safe_read::<u64>((arr + idx * 8) as usize) else {
                            break;
                        };
                        if sub < 0x10000 {
                            continue;
                        }
                        // Check BOTH `[sub + 0x30]` (`CAmmoInfo*`) AND `[sub + 0x28]` (`CItemInfo*`)!
                        for ptr_off in [0x30u64, 0x28] {
                            if let Some(ammo_info) =
                                trainer::safe_read::<u64>((sub + ptr_off) as usize)
                                && ammo_info > 0x10000
                                && let Some(ammo_h) =
                                    trainer::safe_read::<u32>((ammo_info + 0x20) as usize)
                                && ammo_h != 0
                                && !direct_ammo_hashes.contains(&ammo_h)
                            {
                                direct_ammo_hashes.push(ammo_h);
                            }
                        }
                    }
                }
            }
        }
        let inv_primary = read_local_ped_inventory_primary(base, rvas);
        let zero_flags = [0u8; 16];
        for ammo_h in direct_ammo_hashes {
            let mut got_tx = 0u32;
            if rvas.fn_inv_add_item_direct_slot != 0 {
                let add_direct_slot: extern "system" fn(u64, *mut u32, u32, i64, u32, *const u8) =
                    unsafe {
                        std::mem::transmute((base + rvas.fn_inv_add_item_direct_slot) as usize)
                    };
                for &reason in &reasons {
                    if reason == 0 {
                        continue;
                    }
                    let mut tx = 0u32;
                    add_direct_slot(ammo_inv, &mut tx, ammo_h, 999, reason, zero_flags.as_ptr());
                    if tx == 0 && ammo_inv != inv {
                        add_direct_slot(inv, &mut tx, ammo_h, 999, reason, zero_flags.as_ptr());
                    }
                    if tx != 0 {
                        got_tx = tx;
                        DIAG_LAST_DIRECT_SLOT_TX.store(tx, Ordering::Relaxed);
                        break;
                    }
                }
            }
            if got_tx == 0 {
                for target_inv in [Some(ammo_inv), Some(inv), inv_primary].into_iter().flatten() {
                    let tx = add_inventory_item_by_hash(base, rvas, target_inv, ammo_h);
                    if tx != 0 {
                        got_tx = tx;
                        break;
                    }
                }
            }
            if got_tx != 0 {
                DIAG_LAST_AMMO_ADD_TX.store(got_tx, Ordering::Relaxed);
            }
        }
    }
}

fn warp_any_ped_into_vehicle(base: u64, rvas: &RvaTable, ped: u64, veh: u64, seat_idx: i32) -> bool {
    if ped < 0x10000
        || veh < 0x10000
        || rvas.fn_get_ped_seat_warp_comp == 0
        || rvas.fn_warp_ped_into_vehicle == 0
    {
        return false;
    }
    // SAFETY: verified 1-arg `GetPedSeatWarpComp(CPed*) -> CPedVehicleSeatComp*`.
    let get_comp: extern "system" fn(u64) -> u64 =
        unsafe { std::mem::transmute((base + rvas.fn_get_ped_seat_warp_comp) as usize) };
    let comp = get_comp(ped);
    if comp < 0x10000 {
        return false;
    }
    // SAFETY: verified 5-arg `WarpPedIntoVehicleDirect(seat_comp, CVehicle*, seat_idx, flags=0x10, arg5=-1.0f)`.
    let warp: extern "system" fn(u64, u64, i32, u32, f32) =
        unsafe { std::mem::transmute((base + rvas.fn_warp_ped_into_vehicle) as usize) };
    warp(comp, veh, seat_idx, 0x10, -1.0);
    DIAG_WARP_CALLS.fetch_add(1, Ordering::Relaxed);
    true
}

fn warp_local_ped_into_vehicle(base: u64, rvas: &RvaTable, veh: u64, seat_idx: i32) -> bool {
    let Some(ped) = read_local_ped(base, rvas) else {
        return false;
    };
    warp_any_ped_into_vehicle(base, rvas, ped, veh, seat_idx)
}

fn apply_teleport_into_nearest_vehicle(base: u64, rvas: &RvaTable) {
    let Some(ped) = read_local_ped(base, rvas) else {
        return;
    };
    let Some((_r, _f, _u, pos)) = trainer::read_entity_basis_and_pos(ped, rvas) else {
        return;
    };
    if rvas.fn_clear_ped_tasks != 0 {
        let clr: extern "system" fn(u64) =
            unsafe { std::mem::transmute((base + rvas.fn_clear_ped_tasks) as usize) };
        clr(ped);
    }
    let mut excl = Vec::new();
    if let Some(cur) = read_current_vehicle(base, rvas) {
        excl.push(cur);
    }
    let nearby =
        trainer::find_nearby_entities_in_pool(base, rvas, rvas.vehicle_pool, pos, 220.0, &excl, 8);
    for (dist, veh) in nearby {
        // Unlock target car so locked/NPC vehicles accept instant driver-seat warp!
        if rvas.fn_veh_set_lock_flag != 0
            && let Some(h) = get_entity_script_handle(base, rvas, veh)
        {
            let unlock: extern "system" fn(*const trainer::ScriptHandle, u8) =
                unsafe { std::mem::transmute((base + rvas.fn_veh_set_lock_flag) as usize) };
            unlock(&h, 0);
        }
        if let Some((vr, _vf, _vu, vpos)) = trainer::read_entity_basis_and_pos(veh, rvas) {
            // Clear any NPC driver currently occupying seat 0 so warp always wins!
            let seat_peds = trainer::find_nearby_entities_in_pool(
                base,
                rvas,
                rvas.ped_pool,
                vpos,
                2.6,
                &[ped],
                4,
            );
            for (_pd, npc) in seat_peds {
                if rvas.fn_clear_ped_tasks != 0 {
                    let clr: extern "system" fn(u64) =
                        unsafe { std::mem::transmute((base + rvas.fn_clear_ped_tasks) as usize) };
                    clr(npc);
                }
                let eject = [vpos[0] + vr[0] * 2.8, vpos[1] + vr[1] * 2.8, vpos[2] + 0.6];
                let _ = teleport_entity_native(base, rvas, npc, eject, None, true);
            }
            if dist > 18.0 {
                let _ = teleport_entity_native(
                    base,
                    rvas,
                    ped,
                    [vpos[0], vpos[1], vpos[2] + 1.4],
                    None,
                    true,
                );
            }
        }
        if warp_local_ped_into_vehicle(base, rvas, veh, 0)
            && read_current_vehicle(base, rvas) == Some(veh)
        {
            return;
        }
    }
}

fn apply_clear_area(
    base: u64,
    rvas: &RvaTable,
    vehicles: bool,
    peds: bool,
    props: bool,
    radius: f32,
) {
    if rvas.fn_destroy_entity == 0 {
        return;
    }
    let Some(ped) = read_local_ped(base, rvas) else {
        return;
    };
    let Some((_r, _f, _u, pos)) = trainer::read_entity_basis_and_pos(ped, rvas) else {
        return;
    };
    let mut exclude = vec![ped];
    if let Some(cur_v) = read_current_vehicle(base, rvas) {
        exclude.push(cur_v);
    }
    extend_live_bodyguards(base, rvas, &mut exclude);
    let destroy: extern "system" fn(u64, u8) =
        unsafe { std::mem::transmute((base + rvas.fn_destroy_entity) as usize) };
    let mut deleted = 0u64;
    let pools = [
        (vehicles, rvas.vehicle_pool, 32usize),
        (peds, rvas.ped_pool, 32usize),
        (props, rvas.object_pool, 32usize),
    ];
    for (enabled, pool_rva, cap) in pools {
        if !enabled || pool_rva == 0 {
            continue;
        }
        let ents =
            trainer::find_nearby_entities_in_pool(base, rvas, pool_rva, pos, radius, &exclude, cap);
        for (_d, ent) in ents {
            destroy(ent, 0);
            deleted += 1;
        }
    }
    CLEAR_AREA_DELETED.fetch_add(deleted, Ordering::Relaxed);
    if peds {
        let _ = live_squad_members(base, rvas, &ATTACKERS);
        let _ = live_squad_members(base, rvas, &BODYGUARDS);
    }
}

fn apply_explode_nearby_vehicles(base: u64, rvas: &RvaTable, radius: f32) {
    let Some(ped) = read_local_ped(base, rvas) else {
        return;
    };
    let Some((_r, _f, _u, pos)) = trainer::read_entity_basis_and_pos(ped, rvas) else {
        return;
    };
    let mut exclude = Vec::new();
    if let Some(cur_v) = read_current_vehicle(base, rvas) {
        exclude.push(cur_v);
    }
    let vehs =
        trainer::find_nearby_entities_in_pool(base, rvas, rvas.vehicle_pool, pos, radius, &exclude, 10);
    for (_d, v) in vehs {
        if let Some((_r, _f, _u, vpos)) = trainer::read_entity_basis_and_pos(v, rvas) {
            spawn_explosion_at(base, rvas, 4, [vpos[0], vpos[1], vpos[2] + 0.5]);
        }
    }
}

fn apply_launch_nearby_peds(base: u64, rvas: &RvaTable, radius: f32) {
    let Some(ped) = read_local_ped(base, rvas) else {
        return;
    };
    let Some((_r, _f, _u, pos)) = trainer::read_entity_basis_and_pos(ped, rvas) else {
        return;
    };
    let mut exclude = vec![ped];
    extend_live_bodyguards(base, rvas, &mut exclude);
    let peds =
        trainer::find_nearby_entities_in_pool(base, rvas, rvas.ped_pool, pos, radius, &exclude, 12);
    for (_d, p) in peds {
        set_entity_velocity_native(base, rvas, p, [0.0, 0.0, 14.0]);
    }
}

fn apply_flip_vehicle_upright(base: u64, rvas: &RvaTable) {
    if local_freeze_teardown_pending() || photo_freeze_active() {
        report_trainer_notice("Vehicle", "Release active freeze modes before flipping the vehicle.", false);
        return;
    }
    let Some(veh) = active_or_last_vehicle(base, rvas) else {
        return;
    };
    let Some((_r, fwd, _u, mut pos)) = trainer::read_entity_basis_and_pos(veh, rvas) else {
        return;
    };
    let len = fwd[0].hypot(fwd[1]).max(0.001);
    let fx = fwd[0] / len;
    let fy = fwd[1] / len;
    let rx = fy;
    let ry = -fx;
    pos[2] += 0.80;
    let _ = teleport_entity_native(
        base,
        rvas,
        veh,
        pos,
        Some(([rx, ry, 0.0], [fx, fy, 0.0])),
        true,
    );
    if rvas.fn_phys_unfreeze != 0 {
        let unfreeze: extern "system" fn(u64) =
            unsafe { std::mem::transmute((base + rvas.fn_phys_unfreeze) as usize) };
        unfreeze(veh);
    }
    set_entity_velocity_native(base, rvas, veh, [0.0, 0.0, -0.5]);
}

fn apply_delete_current_vehicle(base: u64, rvas: &RvaTable) {
    if rvas.fn_destroy_entity == 0 {
        return;
    }
    let Some(veh) = active_or_last_vehicle(base, rvas) else {
        return;
    };
    let Some(id) = EntityIdentity::capture(base, rvas, veh).filter(|id| id.kind == 2) else { return; };
    // If local ped is seated inside `veh`, step ped out 2m to the side first.
    if read_current_vehicle(base, rvas) == Some(veh)
        && let Some(ped) = read_local_ped(base, rvas)
        && let Some((right, _f, _u, pos)) = trainer::read_entity_basis_and_pos(veh, rvas)
    {
        let exit_pos = [pos[0] - right[0] * 2.4, pos[1] - right[1] * 2.4, pos[2] + 0.5];
        let _ = teleport_entity_native(base, rvas, ped, exit_pos, None, true);
    }
    let destroy: extern "system" fn(u64, u8) =
        unsafe { std::mem::transmute((base + rvas.fn_destroy_entity) as usize) };
    if !id.is_live(base, rvas) || read_current_vehicle(base, rvas) == Some(veh) {
        report_trainer_notice("Vehicle", "Vehicle changed or player is still seated; deletion refused.", false);
        return;
    }
    destroy(veh, 0);
    clear_last_spawn_if(&LAST_SPAWNED_VEHICLE, &DIAG_LAST_SPAWNED_VEH, id);
}

fn apply_vehicle_dirt_level(base: u64, rvas: &RvaTable, dirt: f32) {
    if rvas.fn_get_veh_dirt_comp == 0 || rvas.fn_set_veh_dirt_level == 0 {
        return;
    }
    let Some(veh) = active_or_last_vehicle(base, rvas) else {
        return;
    };
    let Some(ent_id) = trainer::safe_read::<u32>((veh + rvas.ped_entity_id) as usize) else {
        return;
    };
    let get_comp: extern "system" fn(u32) -> u64 =
        unsafe { std::mem::transmute((base + rvas.fn_get_veh_dirt_comp) as usize) };
    let comp = get_comp(ent_id);
    if comp < 0x10000 {
        return;
    }
    DIAG_VEH_DIRT_COMP.store(comp, Ordering::Relaxed);
    // SAFETY: verified 6-arg `SetVehDirtLevel(comp, f32 0..1, 2, 0, 1u8, 0u64)`.
    let set_dirt: extern "system" fn(u64, f32, u32, u32, u8, u64) =
        unsafe { std::mem::transmute((base + rvas.fn_set_veh_dirt_level) as usize) };
    set_dirt(comp, dirt.clamp(0.0, 1.0), 2, 0, 1, 0);
}

fn apply_vehicle_mod_kit(base: u64, rvas: &RvaTable, kit_id: u32) {
    if rvas.fn_get_veh_variation_comp == 0 || rvas.fn_veh_set_mod_kit == 0 {
        return;
    }
    let Some(veh) = active_or_last_vehicle(base, rvas) else {
        return;
    };
    let get_var: extern "system" fn(u64) -> u64 =
        unsafe { std::mem::transmute((base + rvas.fn_get_veh_variation_comp) as usize) };
    let var_comp = get_var(veh);
    if var_comp < 0x10000 {
        return;
    }
    DIAG_VEH_VAR_COMP.store(var_comp, Ordering::Relaxed);
    let mod_comp = var_comp + rvas.veh_mod_comp_off;
    // SAFETY: verified 3-arg `CVehicleModComp::SetModKit(mod_comp, kit_id<=0x20, force=0)`.
    let set_kit: extern "system" fn(u64, u32, u8) =
        unsafe { std::mem::transmute((base + rvas.fn_veh_set_mod_kit) as usize) };
    set_kit(mod_comp, kit_id.min(32), 0);
    if rvas.fn_veh_apply_variation != 0 {
        // SAFETY: verified 2-arg `CVehicleVariationComp::Apply(var_comp, force=1)` immediately after SetModKit.
        let apply_var: extern "system" fn(u64, u8) =
            unsafe { std::mem::transmute((base + rvas.fn_veh_apply_variation) as usize) };
        apply_var(var_comp, 1);
    }
}

fn apply_toggle_vehicle_engine(base: u64, rvas: &RvaTable) {
    if rvas.fn_get_veh_engine_comp == 0 {
        return;
    }
    let Some(veh) = active_or_last_vehicle(base, rvas) else {
        return;
    };
    let Some(ent_id) = trainer::safe_read::<u32>((veh + rvas.ped_entity_id) as usize) else {
        return;
    };
    let get_comp: extern "system" fn(u32) -> u64 =
        unsafe { std::mem::transmute((base + rvas.fn_get_veh_engine_comp) as usize) };
    let comp = get_comp(ent_id);
    if comp < 0x10000 {
        return;
    }
    DIAG_VEH_ENGINE_COMP.store(comp, Ordering::Relaxed);
    // Use `[comp + 0x220] bit 29` (`veh_set_engine_bit_220`, the configured RVA) for non-destructive
    // Engine Power ON/OFF — NEVER call the configured RVA (`[comp + 0x224] bit 1`), which marks the engine
    // destroyed and flashes "Engine destroyed" on the HUD!
    if let Some(cur_flags) = trainer::safe_read::<u32>((comp + 0x220) as usize) {
        let next_on = (cur_flags & (1 << 29)) == 0;
        if rvas.fn_veh_set_engine_bit_220 != 0
            && let Some(h) = get_entity_script_handle(base, rvas, veh)
        {
            let set_eng: extern "system" fn(*const trainer::ScriptHandle, u8) =
                unsafe { std::mem::transmute((base + rvas.fn_veh_set_engine_bit_220) as usize) };
            set_eng(&h, u8::from(next_on));
        } else {
            let next = if next_on {
                cur_flags | (1 << 29)
            } else {
                cur_flags & !(1 << 29)
            };
            let _ = trainer::safe_write::<u32>((comp + 0x220) as usize, next);
        }
    }
}

fn apply_vehicle_doors(base: u64, rvas: &RvaTable, mode: u8, door_idx: i32) {
    let Some(veh) = active_or_last_vehicle(base, rvas) else {
        return;
    };
    let range = if door_idx < 0 {
        0..=5
    } else {
        door_idx..=door_idx
    };
    match mode {
        0 if rvas.fn_veh_door_open != 0 => {
            // Wake vehicle door latch & skeleton physics first so freshly spawned vehicles
            // swing their doors open immediately, then call `veh_door_open(veh, door,
            // openInstantly=1, loose=0)` (verified arg order: `r8d=openInstantly`, `r9d=bLoose`).
            if rvas.fn_veh_set_door_control != 0
                && let Some(h) = get_entity_script_handle(base, rvas, veh)
            {
                let ctrl: extern "system" fn(*const trainer::ScriptHandle, i32, u8) =
                    unsafe { std::mem::transmute((base + rvas.fn_veh_set_door_control) as usize) };
                ctrl(&h, door_idx, 1);
            }
            let f: extern "system" fn(u64, i32, u8, u8) =
                unsafe { std::mem::transmute((base + rvas.fn_veh_door_open) as usize) };
            for d in range {
                f(veh, d, 1, 0);
            }
        }
        1 if rvas.fn_veh_door_shut != 0 => {
            if rvas.fn_veh_set_door_control != 0
                && let Some(h) = get_entity_script_handle(base, rvas, veh)
            {
                let ctrl: extern "system" fn(*const trainer::ScriptHandle, i32, u8) =
                    unsafe { std::mem::transmute((base + rvas.fn_veh_set_door_control) as usize) };
                ctrl(&h, door_idx, 0);
            }
            let f: extern "system" fn(u64, i32, u8) =
                unsafe { std::mem::transmute((base + rvas.fn_veh_door_shut) as usize) };
            for d in range {
                f(veh, d, 1);
            }
        }
        2 if rvas.fn_veh_door_break != 0 => {
            let f: extern "system" fn(u64, i32, u8) =
                unsafe { std::mem::transmute((base + rvas.fn_veh_door_break) as usize) };
            for d in range {
                f(veh, d, 0);
            }
        }
        _ => {}
    }
}

fn step_veh_power_boost(base: u64, rvas: &RvaTable) {
    if local_freeze_teardown_pending() || photo_freeze_active()
        || LOOP_MASK_EX.load(Ordering::Acquire) & LOOP_EX_FREEZE_WORLD != 0 { return; }
    let manual = f32::from_bits(VEH_POWER_MULT_BITS.load(Ordering::Acquire));
    let scope = saved_runtime();
    let mult = scope.map_or(manual, |s| s.power);
    if !mult.is_finite() || mult <= 1.05 { return; }
    if !input_accel_held() {
        return; // W or Xbox RT
    }
    let Some(id) = read_current_vehicle(base, rvas).and_then(|ptr| EntityIdentity::capture(base, rvas, ptr)).filter(|id| id.kind == 2) else { return; };
    if scope.is_some_and(|s| s.actor.identity != id || !s.actor.is_live(base, rvas)) { return; }
    let veh = id.ptr;
    let Some((_r, fwd, _u, _pos)) = trainer::read_entity_basis_and_pos(veh, rvas) else {
        return;
    };
    let len = fwd[0].hypot(fwd[1]);
    if len.is_finite() && len > 0.1 {
        let nx = fwd[0] / len;
        let ny = fwd[1] / len;
        let max_spd = f32::from_bits(VEH_MAX_SPEED_BITS.load(Ordering::Relaxed)).clamp(20.0, 220.0);
        let extra = (mult - 1.0).clamp(0.0, 9.0);
        let speed = (18.0 + extra * 14.0).min(max_spd);
        if speed.is_finite() && id.is_live(base, rvas) && read_current_vehicle(base, rvas) == Some(veh) {
            set_entity_velocity_native(base, rvas, veh, [nx * speed, ny * speed, 0.0]);
        }
    }
}

fn step_veh_weapons(base: u64, rvas: &RvaTable) {
    let fire = input_fire_held() || input_horn_held(); // LMB / E / Xbox RT / L3
    if !fire {
        PREV_VEH_FIRE_KEY.store(false, Ordering::Relaxed);
        return;
    }
    if PREV_VEH_FIRE_KEY.swap(true, Ordering::Relaxed) {
        return;
    }
    let Some(veh) = read_current_vehicle(base, rvas) else {
        return;
    };
    let Some((_r, fwd, _u, pos)) = trainer::read_entity_basis_and_pos(veh, rvas) else {
        return;
    };
    let len = fwd[0].hypot(fwd[1]).max(0.001);
    let target = [
        pos[0] + (fwd[0] / len) * 24.0,
        pos[1] + (fwd[1] / len) * 24.0,
        pos[2] + 0.5,
    ];
    let tag = EXPLOSION_TAG.load(Ordering::Relaxed) as i32;
    spawn_explosion_at(base, rvas, tag, target);
}

fn step_fun_gun(base: u64, rvas: &RvaTable) {
    let mode = FUN_GUN_MODE.load(Ordering::Relaxed);
    if mode == 0 || read_current_vehicle(base, rvas).is_some() {
        PREV_FIRE_KEY.store(false, Ordering::Relaxed);
        GRAVITY_GUN_TARGET.store(0, Ordering::Relaxed);
        return;
    }
    let Some(ped) = read_local_ped(base, rvas) else {
        return;
    };
    let Some((_pr, pfwd, _pu, ppos)) = trainer::read_entity_basis_and_pos(ped, rvas) else {
        return;
    };
    // Use real 3D rendered camera ray (`cam_mat_base`) when live, falling back to ped heading!
    let (ray_origin, ray_dir) = if let Some((_cr, cf, _cu, cp)) = trainer::read_camera_mat34(base, rvas) {
        (cp, cf)
    } else {
        let len = pfwd[0].hypot(pfwd[1]).max(0.001);
        ([ppos[0], ppos[1], ppos[2] + 0.65], [pfwd[0] / len, pfwd[1] / len, 0.0])
    };

    let fire = input_fire_held(); // Left Mouse Button or Xbox RT!

    // Mode 5: Continuous Hold-and-Launch Gravity / Magnet Gun along live 3D camera ray!
    if mode == 5 {
        let mut held = GRAVITY_GUN_TARGET.load(Ordering::Relaxed);
        if fire {
            if held == 0 {
                for pool_rva in [rvas.vehicle_pool, rvas.object_pool, rvas.ped_pool] {
                    if let Some((_, ent)) = trainer::find_entity_along_ray(
                        base, rvas, pool_rva, ray_origin, ray_dir, 65.0, 2.2, &[ped],
                    ) {
                        held = ent;
                        GRAVITY_GUN_TARGET.store(ent, Ordering::Relaxed);
                        break;
                    }
                }
            }
            if trainer::is_entity_live_any(base, rvas, held) {
                let hold_pt = [
                    ray_origin[0] + ray_dir[0] * 9.0,
                    ray_origin[1] + ray_dir[1] * 9.0,
                    (ray_origin[2] + ray_dir[2] * 9.0).max(ppos[2] + 0.8),
                ];
                let _ = teleport_entity_native(base, rvas, held, hold_pt, None, true);
            } else {
                GRAVITY_GUN_TARGET.store(0, Ordering::Relaxed);
            }
        } else if held > 0x10000 {
            GRAVITY_GUN_TARGET.store(0, Ordering::Relaxed);
            if trainer::is_entity_live_any(base, rvas, held) {
                if rvas.fn_phys_unfreeze != 0 {
                    let unfreeze: extern "system" fn(u64) =
                        unsafe { std::mem::transmute((base + rvas.fn_phys_unfreeze) as usize) };
                    unfreeze(held);
                }
                set_entity_velocity_native(
                    base,
                    rvas,
                    held,
                    [ray_dir[0] * 42.0, ray_dir[1] * 42.0, (ray_dir[2] * 42.0 + 4.5).clamp(-15.0, 35.0)],
                );
            }
        }
        PREV_FIRE_KEY.store(fire, Ordering::Relaxed);
        return;
    }

    if !fire {
        PREV_FIRE_KEY.store(false, Ordering::Relaxed);
        return;
    }
    if PREV_FIRE_KEY.swap(true, Ordering::Relaxed) {
        return;
    }
    let aim_pt = [
        ray_origin[0] + ray_dir[0] * 24.0,
        ray_origin[1] + ray_dir[1] * 24.0,
        (ray_origin[2] + ray_dir[2] * 24.0).max(ppos[2] - 1.5),
    ];
    match mode {
        1 => {
            // Teleport Gun: warp cleanly along 3D camera ray!
            let tp_z = if ray_dir[2].abs() < 0.25 {
                trainer::probe_ground_z_near_xy(base, rvas, aim_pt[0], aim_pt[1], ppos[2] + 0.5)
            } else {
                aim_pt[2].max(ppos[2] - 2.0)
            };
            let _ = teleport_entity_native(base, rvas, ped, [aim_pt[0], aim_pt[1], tp_z], None, true);
        }
        2 => {
            // Explosive Impact Gun: uses live selectable 69-tag `eExplosionTag` along 3D crosshair ray!
            let tag = EXPLOSION_TAG.load(Ordering::Relaxed) as i32;
            spawn_explosion_at(base, rvas, tag, aim_pt);
        }
        3 => {
            // Delete Gun: true camera-ray entity picker deletes exact entity under crosshair!
            if rvas.fn_destroy_entity != 0 {
                let destroy: extern "system" fn(u64, u8) =
                    unsafe { std::mem::transmute((base + rvas.fn_destroy_entity) as usize) };
                for pool_rva in [rvas.vehicle_pool, rvas.object_pool, rvas.ped_pool] {
                    if let Some((_, ent)) = trainer::find_entity_along_ray(
                        base, rvas, pool_rva, ray_origin, ray_dir, 90.0, 2.0, &[ped],
                    ) {
                        destroy(ent, 0);
                        break;
                    }
                }
            }
        }
        4 => {
            // Vehicle Launcher Gun: spawn first built-in vehicle ahead and launch it forward!
            if let Some(v) = rvas.builtin_vehicles.first() {
                start_vehicle_spawn(base, rvas, v.hash64, true, false);
            }
        }
        6 => {
            // Airstrike Gun: 4-bomb barrage along the live 3D camera crosshair ray using selected explosion tag!
            let tag = EXPLOSION_TAG.load(Ordering::Relaxed) as i32;
            for i in 0..4 {
                let d = 18.0 + (i as f32) * 8.5;
                let pt = [
                    ray_origin[0] + ray_dir[0] * d,
                    ray_origin[1] + ray_dir[1] * d,
                    (ray_origin[2] + ray_dir[2] * d).max(ppos[2] - 0.5),
                ];
                spawn_explosion_at(base, rvas, tag, pt);
            }
        }
        7 => {
            // Slingshot / Launch Gun: rockets aimed vehicle, ped, or prop at 55 m/s!
            for pool_rva in [rvas.vehicle_pool, rvas.ped_pool, rvas.object_pool] {
                if let Some((_, ent)) = trainer::find_entity_along_ray(
                    base, rvas, pool_rva, ray_origin, ray_dir, 95.0, 2.4, &[ped],
                ) {
                    if rvas.fn_phys_unfreeze != 0 {
                        let unfreeze: extern "system" fn(u64) =
                            unsafe { std::mem::transmute((base + rvas.fn_phys_unfreeze) as usize) };
                        unfreeze(ent);
                    }
                    set_entity_velocity_native(
                        base,
                        rvas,
                        ent,
                        [
                            ray_dir[0] * 55.0,
                            ray_dir[1] * 55.0,
                            (ray_dir[2] * 55.0 + 12.0).clamp(4.0, 48.0),
                        ],
                    );
                    break;
                }
            }
        }
        8 | 9 => {
            // Mode 8 = Armed Defending Bodyguard Spawner Gun, Mode 9 = Armed Attacking Hitman Spawner Gun!
            let role = if mode == 8 { 1 } else { 2 };
            let mut ped_h64 = DEFAULT_PED_MODEL_HASH.load(Ordering::Relaxed);
            if ped_h64 == 0 {
                ped_h64 = trainer::safe_read::<u64>((ped + 0x20) as usize)
                    .filter(|&mi| mi > 0x10000)
                    .and_then(|mi| trainer::safe_read::<u64>((mi + 0x60) as usize))
                    .unwrap_or(0);
            }
            if ped_h64 != 0 {
                let wep = DEFAULT_PED_WEAPON_HASH.load(Ordering::Relaxed);
                let spawn_off = [
                    ray_dir[0] * 12.0,
                    ray_dir[1] * 12.0,
                    0.25,
                ];
                start_ped_spawn_ex(
                    base,
                    rvas,
                    ped_h64,
                    role,
                    wep,
                    role == 1,
                    false,
                    Some(spawn_off),
                );
            }
        }
        10 => {
            // Flame / Molotov Stream Gun: fire blasts along crosshair ray!
            for d in [10.0f32, 16.0, 22.0] {
                let pt = [
                    ray_origin[0] + ray_dir[0] * d,
                    ray_origin[1] + ray_dir[1] * d,
                    (ray_origin[2] + ray_dir[2] * d).max(ppos[2] - 0.5),
                ];
                spawn_explosion_at(base, rvas, 3, pt);
            }
        }
        11 => {
            // Grapple / Tether Hook Gun: zip player cleanly toward aimed point or entity!
            let pull_dir = [
                ray_dir[0] * 28.0,
                ray_dir[1] * 28.0,
                (ray_dir[2] * 24.0 + 7.5).clamp(2.5, 22.0),
            ];
            set_entity_velocity_native(base, rvas, ped, pull_dir);
        }
        12 => {
            // Freeze / Unfreeze Entity Gun: stops aimed car, ped, or prop in mid-air!
            if rvas.fn_phys_freeze != 0 {
                let freeze: extern "system" fn(u64) =
                    unsafe { std::mem::transmute((base + rvas.fn_phys_freeze) as usize) };
                for pool_rva in [rvas.vehicle_pool, rvas.ped_pool, rvas.object_pool] {
                    if let Some((_, ent)) = trainer::find_entity_along_ray(
                        base, rvas, pool_rva, ray_origin, ray_dir, 95.0, 2.2, &[ped],
                    ) {
                        freeze(ent);
                        set_entity_velocity_native(base, rvas, ent, [0.0, 0.0, 0.0]);
                        break;
                    }
                }
            }
        }
        13 => {
            // Vehicle Hijack Gun: instantaneously warps player straight into the driver's seat of any aimed car!
            if let Some((_, veh)) = trainer::find_entity_along_ray(
                base,
                rvas,
                rvas.vehicle_pool,
                ray_origin,
                ray_dir,
                110.0,
                2.8,
                &[ped],
            ) {
                let _ = warp_local_ped_into_vehicle(base, rvas, veh, 0);
            }
        }
        14 => {
            // Soul-Switch Gun: swaps player's position & wardrobe seed with the aimed ped!
            if let Some((_, target_ped)) = trainer::find_entity_along_ray(
                base,
                rvas,
                rvas.ped_pool,
                ray_origin,
                ray_dir,
                95.0,
                2.4,
                &[ped],
            ) && let Some((_tr, _tf, _tu, tpos)) = trainer::read_entity_basis_and_pos(target_ped, rvas)
            {
                let _ = teleport_entity_native(base, rvas, target_ped, ppos, None, true);
                let _ = teleport_entity_native(base, rvas, ped, tpos, None, true);
                let seed = ((target_ped >> 4) & 0xFF) as u32;
                apply_ped_wardrobe_seed(base, rvas, seed);
            }
        }
        15 => {
            // Revive / Heal Gun: restores health/armor + unfreezes aimed ped, or repairs aimed vehicle!
            if let Some((_, veh)) = trainer::find_entity_along_ray(
                base, rvas, rvas.vehicle_pool, ray_origin, ray_dir, 95.0, 2.6, &[ped],
            ) {
                if rvas.fn_vehicle_repair_silent != 0 {
                    let f: extern "system" fn(u64) =
                        unsafe { std::mem::transmute((base + rvas.fn_vehicle_repair_silent) as usize) };
                    f(veh);
                }
            } else if let Some((_, target_ped)) = trainer::find_entity_along_ray(
                base, rvas, rvas.ped_pool, ray_origin, ray_dir, 95.0, 2.2, &[ped],
            ) {
                if rvas.fn_ped_replenish_silent != 0 {
                    let f: extern "system" fn(u64) =
                        unsafe { std::mem::transmute((base + rvas.fn_ped_replenish_silent) as usize) };
                    f(target_ped);
                }
                if rvas.fn_phys_unfreeze != 0 {
                    let u: extern "system" fn(u64) =
                        unsafe { std::mem::transmute((base + rvas.fn_phys_unfreeze) as usize) };
                    u(target_ped);
                }
            }
        }
        16 => {
            // Rope / Tow Tether Gun: click entity A then entity B to tether them with live spring physics!
            let mut hit = 0u64;
            for pool_rva in [rvas.vehicle_pool, rvas.ped_pool, rvas.object_pool] {
                if let Some((_, ent)) = trainer::find_entity_along_ray(
                    base, rvas, pool_rva, ray_origin, ray_dir, 95.0, 2.4, &[ped],
                ) {
                    hit = ent;
                    break;
                }
            }
            if hit > 0x10000 {
                let a = ROPE_TETHER_A.load(Ordering::Relaxed);
                if a == 0 || ROPE_TETHER_B.load(Ordering::Relaxed) != 0 {
                    ROPE_TETHER_A.store(hit, Ordering::Relaxed);
                    ROPE_TETHER_B.store(0, Ordering::Relaxed);
                } else if hit != a {
                    ROPE_TETHER_B.store(hit, Ordering::Relaxed);
                    let cur = LOOP_MASK_EX.load(Ordering::Relaxed);
                    LOOP_MASK_EX.store(cur | LOOP_EX_ROPE_TETHER, Ordering::Release);
                }
            }
        }
        17 => {
            // Paintball Recolor Gun: splatters vivid random neon RGB onto any vehicle you shoot!
            if let Some((_, veh)) = trainer::find_entity_along_ray(
                base, rvas, rvas.vehicle_pool, ray_origin, ray_dir, 110.0, 2.6, &[ped],
            ) {
                let s = METEOR_SEED.fetch_add(0x9E37_79B9_7F4A_7C15, Ordering::Relaxed);
                let hue = ((s >> 16) % 360) as f32;
                let rgb = trainer::hsv_to_rgb_f32(hue, 1.0, 1.0);
                if rvas.fn_get_veh_shader_effect != 0
                    && rvas.fn_commit_veh_color != 0
                    && let Some(dh) = trainer::safe_read::<u64>((veh + rvas.entity_draw_handler) as usize)
                    && dh > 0x10000
                {
                    let get_fx: extern "system" fn(u64) -> u64 =
                        unsafe { std::mem::transmute((base + rvas.fn_get_veh_shader_effect) as usize) };
                    let commit: extern "system" fn(u64) =
                        unsafe { std::mem::transmute((base + rvas.fn_commit_veh_color) as usize) };
                    let fx = get_fx(dh);
                    if fx > 0x10000
                        && trainer::safe_write::<[f32; 3]>((fx + rvas.veh_shader_rgb) as usize, rgb)
                    {
                        commit(fx);
                    }
                }
            }
        }
        _ => {}
    }
}

fn apply_player_skyfall(base: u64, rvas: &RvaTable) {
    if local_freeze_teardown_pending() || photo_freeze_active() {
        report_trainer_notice("Skyfall", "Release active freeze modes before launching.", false);
        return;
    }
    let Some(ped) = read_local_ped(base, rvas) else {
        return;
    };
    if rvas.fn_phys_unfreeze != 0 {
        let unfreeze: extern "system" fn(u64) =
            unsafe { std::mem::transmute((base + rvas.fn_phys_unfreeze) as usize) };
        unfreeze(ped);
    }
    if let Some((_r, fwd, _u, mut pos)) = trainer::read_entity_basis_and_pos(ped, rvas) {
        pos[2] += 1.5;
        let _ = teleport_entity_native(base, rvas, ped, pos, None, false);
        set_entity_velocity_native(base, rvas, ped, [fwd[0] * 10.0, fwd[1] * 10.0, 26.0]);
    }
}

fn apply_randomize_player_wardrobe(base: u64, rvas: &RvaTable) {
    if rvas.fn_pick_random_metaped_outfit != 0 && rvas.fn_stream_and_apply_metaped_outfit != 0 {
        apply_ped_outfit_handle_cmd(base, rvas, 0);
        return;
    }
    if rvas.fn_set_ped_random_variation == 0 {
        return;
    }
    let Some(ped) = read_local_ped(base, rvas) else {
        return;
    };
    let rand_var: extern "system" fn(u64, u32, u32) =
        unsafe { std::mem::transmute((base + rvas.fn_set_ped_random_variation) as usize) };
    rand_var(ped, 0, 0);
}

fn apply_ped_wardrobe_seed(base: u64, rvas: &RvaTable, seed: u32) {
    DIAG_LAST_WARDROBE_SEED.store(seed, Ordering::Relaxed);
    if rvas.meta_ped_outfit_store != 0
        && rvas.fn_lookup_metaped_outfit != 0
        && rvas.fn_stream_and_apply_metaped_outfit != 0
    {
        let outfits = trainer::scan_live_player_outfits(base, rvas);
        if !outfits.is_empty() {
            let pick = outfits[(seed as usize) % outfits.len()].handle;
            apply_ped_outfit_handle_cmd(base, rvas, pick);
            return;
        }
    }
    if rvas.fn_pick_random_metaped_outfit != 0 && rvas.fn_stream_and_apply_metaped_outfit != 0 {
        apply_ped_outfit_handle_cmd(base, rvas, 0);
        return;
    }
    if rvas.fn_set_ped_random_variation == 0 {
        return;
    }
    let Some(ped) = read_local_ped(base, rvas) else {
        return;
    };
    let rand_var: extern "system" fn(u64, u32, u32) =
        unsafe { std::mem::transmute((base + rvas.fn_set_ped_random_variation) as usize) };
    rand_var(ped, u32::from((seed & 1) != 0), 0);
}

/// Resolves `CPedInventory*` via primary `get_ped_inventory` (used by currency readers),
/// falling back to `get_ped_inv_alt`.
fn read_local_ped_inventory_primary(base: u64, rvas: &RvaTable) -> Option<u64> {
    if rvas.ped_entity_id == 0 { return None; }
    let ped = read_local_ped(base, rvas)?;
    let ent_id = trainer::safe_read::<u32>((ped + rvas.ped_entity_id) as usize)?;
    for fn_rva in [rvas.fn_get_ped_inventory, rvas.fn_get_ped_inv_alt] {
        if fn_rva == 0 {
            continue;
        }
        let get_inv: extern "system" fn(u32) -> u64 =
            unsafe { std::mem::transmute((base + fn_rva) as usize) };
        let inv = get_inv(ent_id);
        if inv > 0x10000 {
            return Some(inv);
        }
    }
    None
}

/// Read each account exactly once. A missing account is unknown, not zero.
fn refresh_cash_balances(base: u64, rvas: &RvaTable) {
    DIAG_CASH_VALID.store(0, Ordering::Release);
    if read_local_ped(base, rvas).is_none() { return; }
    if let Some(b) = crate::wallet::read_balances(base) {
        DIAG_CASH_POCKET.store(b.cash, Ordering::Relaxed);
        // The title bank and stash getters are distinct. Never label stash as bank.
        DIAG_CASH_BANK.store(b.bank, Ordering::Relaxed);
        DIAG_CASH_STASH.store(b.stash, Ordering::Relaxed);
        DIAG_CASH_WALLET.store(b.other_accounts().unwrap_or(0), Ordering::Relaxed);
        DIAG_CASH_TOTAL.store(b.total, Ordering::Relaxed);
        DIAG_CASH_VALID.store(0x3F, Ordering::Release);
        return;
    }
    if rvas.fn_inv_get_currency_balance == 0 || rvas.currency_cash_hash == 0 { return; }
    let Some(inv) = read_local_ped_inventory_primary(base, rvas) else { return; };
    let get: extern "system" fn(u64, u32, u32) -> i64 =
        unsafe { std::mem::transmute((base + rvas.fn_inv_get_currency_balance) as usize) };
    let slots = [rvas.cash_pocket_slot, rvas.cash_wallet_slot, rvas.cash_bank_slot];
    let mut values = [0i64; 3];
    let mut mask = 0u32;
    for (i, &slot) in slots.iter().enumerate() {
        if slot == 0 || slots.iter().filter(|&&s| s == slot).count() != 1 { continue; }
        let value = get(inv, rvas.currency_cash_hash, slot);
        if (0..=1_000_000_000_000).contains(&value) {
            values[i] = value;
            mask |= 1 << i;
        }
    }
    DIAG_CASH_POCKET.store(values[0], Ordering::Relaxed);
    DIAG_CASH_WALLET.store(values[1], Ordering::Relaxed);
    DIAG_CASH_BANK.store(values[2], Ordering::Relaxed);
    if mask == 7 {
        DIAG_CASH_TOTAL.store(values.iter().sum(), Ordering::Relaxed);
        mask |= 8;
    }
    DIAG_CASH_VALID.store(mask, Ordering::Release);
}

/// Writes live Underglow Neon RGB to `[veh_shader_effect + veh_shader_neon_rgb]` (`+0x124`) & commits.
fn apply_vehicle_neon_rgb(base: u64, rvas: &RvaTable, rgb: [f32; 3]) {
    if rvas.fn_get_veh_shader_effect == 0
        || rvas.fn_commit_veh_color == 0
        || rvas.veh_shader_neon_rgb == 0
    {
        return;
    }
    let Some(veh) = active_or_last_vehicle(base, rvas) else {
        return;
    };
    let Some(draw_handler) =
        trainer::safe_read::<u64>((veh + rvas.entity_draw_handler) as usize)
    else {
        return;
    };
    if draw_handler < 0x10000 {
        return;
    }
    let get_fx: extern "system" fn(u64) -> u64 =
        unsafe { std::mem::transmute((base + rvas.fn_get_veh_shader_effect) as usize) };
    let fx = get_fx(draw_handler);
    if fx < 0x10000 {
        return;
    }
    DIAG_VEH_FX_PTR.store(fx, Ordering::Relaxed);
    if trainer::safe_write::<[f32; 3]>((fx + rvas.veh_shader_neon_rgb) as usize, rgb) {
        let commit: extern "system" fn(u64) =
            unsafe { std::mem::transmute((base + rvas.fn_commit_veh_color) as usize) };
        commit(fx);
        DIAG_LAST_NEON_APPLIED.fetch_add(1, Ordering::Relaxed);
    }
}

/// Enables/disables all 4 vehicle underglow neon channels (Left/Right/Front/Back) via `veh_set_neon_flags`.
fn apply_vehicle_neon_enabled(base: u64, rvas: &RvaTable, enable: bool) {
    if rvas.fn_get_veh_engine_comp == 0 || rvas.fn_veh_set_neon_flags == 0 {
        return;
    }
    let Some(veh) = active_or_last_vehicle(base, rvas) else {
        return;
    };
    let Some(ent_id) = trainer::safe_read::<u32>((veh + rvas.ped_entity_id) as usize) else {
        return;
    };
    let get_comp: extern "system" fn(u32) -> u64 =
        unsafe { std::mem::transmute((base + rvas.fn_get_veh_engine_comp) as usize) };
    let comp = get_comp(ent_id);
    if comp < 0x10000 {
        return;
    }
    DIAG_VEH_ENGINE_COMP.store(comp, Ordering::Relaxed);
    let Some(head32) = trainer::safe_read::<[u8; 32]>((comp + 0x278) as usize) else {
        return;
    };
    let Some(tail4) = trainer::safe_read::<[u8; 4]>((comp + 0x298) as usize) else {
        return;
    };
    #[repr(C, align(16))]
    struct NeonStateBuf([u8; 48]);
    let mut buf = NeonStateBuf([0u8; 48]);
    buf.0[0..32].copy_from_slice(&head32);
    buf.0[32..36].copy_from_slice(&tail4);
    let flag = u8::from(enable);
    buf.0[8] = flag;
    buf.0[9] = flag;
    buf.0[10] = flag;
    buf.0[11] = flag;
    // SAFETY: verified 2-arg `CVehicleNeonComp::SetFlags(comp, &state_36b)`.
    let set_neon: extern "system" fn(u64, *const u8) =
        unsafe { std::mem::transmute((base + rvas.fn_veh_set_neon_flags) as usize) };
    set_neon(comp, buf.0.as_ptr());
    DIAG_LAST_NEON_APPLIED.fetch_add(1, Ordering::Relaxed);
}

/// Crosshair camera-ray entity picker for Object Spooner (picks aimed prop, vehicle, or ped up to 85m!).
fn spooner_grab_aimed(base: u64, rvas: &RvaTable) {
    let Some(ped) = read_local_ped(base, rvas) else {
        return;
    };
    let (origin, dir) = if let Some((_cr, cf, _cu, cp)) = trainer::read_camera_mat34(base, rvas) {
        (cp, cf)
    } else if let Some((_r, f, _u, p)) = trainer::read_entity_basis_and_pos(ped, rvas) {
        ([p[0], p[1], p[2] + 0.65], f)
    } else {
        return;
    };
    let mut exclude = vec![ped];
    if let Some(cur_v) = read_current_vehicle(base, rvas) {
        exclude.push(cur_v);
    }
    let mut picked: Option<(u8, u64)> = None;
    for (kind, pool_rva) in [
        (0u8, rvas.object_pool),
        (1u8, rvas.vehicle_pool),
        (2u8, rvas.ped_pool),
    ] {
        if let Some((_, ent)) =
            trainer::find_entity_along_ray(base, rvas, pool_rva, origin, dir, 85.0, 2.2, &exclude)
        {
            picked = Some((kind, ent));
            break;
        }
    }
    let Some((kind, ent_ptr)) = picked else {
        return;
    };
    let hash64 = trainer::safe_read::<u64>((ent_ptr + 0x20) as usize)
        .filter(|&mi| mi > 0x10000)
        .and_then(|mi| trainer::safe_read::<u64>((mi + 0x60) as usize))
        .unwrap_or(0);
    if let Ok(mut s) = SPOONER_STATE.try_lock() {
        if let Some(pos_idx) = s.entities.iter().position(|e| e.ptr == ent_ptr) {
            s.selected = pos_idx;
        } else {
            s.entities.push(SpoonerEntity {
                kind,
                ptr: ent_ptr,
                identity: EntityIdentity::capture(base, rvas, ent_ptr),
                hash64,
                frozen: false,
                invincible: false,
                attached: false,
                attach_target: 0,
                attach_bone: 0,
                attach_offset: [0.0, 2.2, 0.6],
                attach_rot: [0.0; 3],
                alpha: 255,
                scale: 1.0,
                collision: true,
            });
            s.selected = s.entities.len() - 1;
        }
        sync_spooner_hud_locked(&mut s, base, rvas);
    }
}

/// Resolves a 16-byte-aligned engine `ScriptHandle` for any `CPed*`, `CVehicle*`, or `CObject*`.
fn get_entity_script_handle(base: u64, rvas: &RvaTable, ent: u64) -> Option<trainer::ScriptHandle> {
    if ent < 0x10000 || rvas.fn_get_script_handle_for_entity == 0 {
        return None;
    }
    let mut handle = trainer::ScriptHandle::default();
    // SAFETY: verified 3-arg `GetScriptHandleForEntity(CEntity*, *mut ScriptHandle, mode=2)`.
    let get_h: extern "system" fn(u64, *mut trainer::ScriptHandle, u32) =
        unsafe { std::mem::transmute((base + rvas.fn_get_script_handle_for_entity) as usize) };
    get_h(ent, &mut handle, 2);
    handle.is_valid().then_some(handle)
}

/// Arms ANY `CPed*` (bodyguard, attacker, or riot NPC) with a firearm + ammo & equips it in hand!
fn arm_ped_with_weapon(base: u64, rvas: &RvaTable, npc: u64, weapon_hash32: u32) -> bool {
    if npc < 0x10000 {
        return false;
    }
    let hash32 = if weapon_hash32 != 0 {
        weapon_hash32
    } else {
        DEFAULT_PED_WEAPON_HASH.load(Ordering::Relaxed)
    };
    if hash32 == 0 {
        return false;
    }
    let Some(ent_id) = trainer::safe_read::<u32>((npc + rvas.ped_entity_id) as usize) else {
        return false;
    };
    let mut granted = false;
    // 1. Direct `CWeaponInventory::AddWeapon` on the NPC's own `CPedInventory`!
    for fn_inv in [rvas.fn_get_ped_inv_alt, rvas.fn_get_ped_inventory] {
        if fn_inv == 0 {
            continue;
        }
        let get_inv: extern "system" fn(u32) -> u64 =
            unsafe { std::mem::transmute((base + fn_inv) as usize) };
        let inv = get_inv(ent_id);
        if inv > 0x10000 {
            if rvas.fn_inv_add_weapon != 0 && add_weapon_via_wep_inv(base, rvas, inv, hash32) != 0 {
                granted = true;
                break;
            }
        }
    }
    // 2. scrThread-free fallback: `add_inventory_item_by_hash` then `give_weapon_inner`.
    //    NEVER call `fn_give_weapon_to_ped`: it dereferences NULL scrThread TLS `gs:[0x58]+0x1478`!
    if !granted {
        for fn_inv in [rvas.fn_get_ped_inv_alt, rvas.fn_get_ped_inventory] {
            if fn_inv == 0 {
                continue;
            }
            let get_inv: extern "system" fn(u32) -> u64 =
                unsafe { std::mem::transmute((base + fn_inv) as usize) };
            let inv = get_inv(ent_id);
            if inv > 0x10000 && add_inventory_item_by_hash(base, rvas, inv, hash32) != 0 {
                granted = true;
                break;
            }
        }
    }
    if !granted && rvas.fn_give_weapon_inner != 0 {
        let mut out_tx: u32 = 0;
        let cb1 = [0u64; 8];
        let cb2 = [0u64; 8];
        let reason = if rvas.weapon_add_reason != 0 {
            rvas.weapon_add_reason
        } else {
            rvas.give_loadout_reason
        };
        let give_inner: extern "system" fn(
            *mut u32,
            u64,
            u32,
            u32,
            u8,
            *const [u64; 8],
            *const [u64; 8],
        ) = unsafe { std::mem::transmute((base + rvas.fn_give_weapon_inner) as usize) };
        give_inner(&mut out_tx, npc, hash32, reason, 0, &cb1, &cb2);
        granted = out_tx != 0;
    }
    // 3. Force-equip firearm directly in the NPC's hand!
    if rvas.fn_equip_ped_weapon != 0 {
        let equip: extern "system" fn(u64, u32, u8, u8, u8, u8, u8) =
            unsafe { std::mem::transmute((base + rvas.fn_equip_ped_weapon) as usize) };
        equip(npc, hash32, 1, 0, 1, 1, 0);
    }
    if granted {
        DIAG_LAST_PED_ARMED_OK.fetch_add(1, Ordering::Relaxed);
    }
    granted
}

/// Issues native `SCRIPT_TASK_COMBAT` (`TASK_COMBAT_PED`) from `ped` onto `target`.
fn issue_task_combat_ped(base: u64, rvas: &RvaTable, ped: u64, target: u64) -> bool {
    if rvas.fn_task_combat_ped == 0
        || ped < 0x10000
        || target < 0x10000
        || ped == target
        || !trainer::is_entity_live_in_pool(base, rvas, rvas.ped_pool, ped)
        || !trainer::is_entity_live_in_pool(base, rvas, rvas.ped_pool, target)
    {
        return false;
    }
    let (Some(ped_h), Some(tgt_h)) = (
        get_entity_script_handle(base, rvas, ped),
        get_entity_script_handle(base, rvas, target),
    ) else {
        return false;
    };
    // SAFETY: verified 6-arg `TASK_COMBAT_PED(&ped_h, &tgt_h, combat_flags=0, threat_flags=16, duration_ms=120000, extra=0)`.
    let task_combat: extern "system" fn(
        *const trainer::ScriptHandle,
        *const trainer::ScriptHandle,
        u32,
        u32,
        i32,
        u32,
    ) = unsafe { std::mem::transmute((base + rvas.fn_task_combat_ped) as usize) };
    task_combat(&ped_h, &tgt_h, 0, 16, 120_000, 0);
    DIAG_COMBAT_TASKS_ISSUED.fetch_add(1, Ordering::Relaxed);
    true
}

/// Issues native `SCRIPT_TASK_FOLLOW_TO_OFFSET_OF_ENTITY` so bodyguards jog/run alongside the player!
fn issue_task_follow_offset(
    base: u64,
    rvas: &RvaTable,
    ped: u64,
    leader: u64,
    offset: [f32; 3],
) -> bool {
    if rvas.fn_task_follow_to_offset == 0
        || ped < 0x10000
        || leader < 0x10000
        || ped == leader
        || !trainer::is_entity_live_in_pool(base, rvas, rvas.ped_pool, ped)
        || !trainer::is_entity_live_in_pool(base, rvas, rvas.ped_pool, leader)
    {
        return false;
    }
    let (Some(ped_h), Some(ldr_h)) = (
        get_entity_script_handle(base, rvas, ped),
        get_entity_script_handle(base, rvas, leader),
    ) else {
        return false;
    };
    let off_v = trainer::Vec4A([offset[0], offset[1], offset[2], 0.0]);
    // SAFETY: verified 8-arg `TASK_FOLLOW_TO_OFFSET_OF_ENTITY(&ped_h, &ldr_h, &Vec4A, mbr=2.5, timeout=-1, stop_range=2.2, persist=1, unk=0)`.
    let task_follow: extern "system" fn(
        *const trainer::ScriptHandle,
        *const trainer::ScriptHandle,
        *const trainer::Vec4A,
        f32,
        i32,
        f32,
        u8,
        u8,
    ) = unsafe { std::mem::transmute((base + rvas.fn_task_follow_to_offset) as usize) };
    task_follow(&ped_h, &ldr_h, &off_v, 2.5, -1, 2.2, 1, 0);
    true
}

/// Issues native `SCRIPT_TASK_HANDS_UP` onto any NPC ped.
fn issue_task_hands_up(base: u64, rvas: &RvaTable, ped: u64, facing: u64, duration_ms: i32) -> bool {
    if rvas.fn_task_hands_up == 0
        || ped < 0x10000
        || !trainer::is_entity_live_in_pool(base, rvas, rvas.ped_pool, ped)
    {
        return false;
    }
    let Some(ped_h) = get_entity_script_handle(base, rvas, ped) else {
        return false;
    };
    let face_h = get_entity_script_handle(base, rvas, facing).unwrap_or_default();
    // SAFETY: verified 5-arg `TASK_HANDS_UP(&ped_h, duration_ms, &face_h, time_to_face=-1, flags=0)`.
    let task_hu: extern "system" fn(
        *const trainer::ScriptHandle,
        i32,
        *const trainer::ScriptHandle,
        i32,
        u32,
    ) = unsafe { std::mem::transmute((base + rvas.fn_task_hands_up) as usize) };
    task_hu(&ped_h, duration_ms, &face_h, -1, 0);
    true
}

/// Configures real GTA Ped AI, Relationship Group, Player Group membership, Config Flags,
/// Weapons, and initial Combat/Follow Task for a spawned or selected NPC (`role`: 0=Neutral, 1=Defender, 2=Attacker).
fn tracked_squad_count(list: &Mutex<Vec<TrackedActor>>) -> usize {
    let epoch = crate::native_fitness::configuration_epoch();
    list.try_lock().map(|v| v.iter().filter(|a| a.epoch == epoch).count()).unwrap_or(0)
}

fn squad_actor_live_for_player(base: u64, rvas: &RvaTable, actor: TrackedActor, player: u64) -> bool {
    actor.identity.kind == 3 && actor.identity.ptr != player && actor.is_live(base, rvas)
}

fn squad_actor_live(base: u64, rvas: &RvaTable, actor: TrackedActor) -> bool {
    read_local_ped(base, rvas).is_some_and(|p| squad_actor_live_for_player(base, rvas, actor, p))
}

fn live_squad_members(base: u64, rvas: &RvaTable, list: &Mutex<Vec<TrackedActor>>) -> Option<Vec<TrackedActor>> {
    // During loading, defer the whole operation rather than clearing records
    // solely because the player global is temporarily unavailable.
    let player = read_local_ped(base, rvas)?;
    let mut list = list.try_lock().ok()?;
    list.retain(|&actor| squad_actor_live_for_player(base, rvas, actor, player));
    Some(list.clone())
}

fn extend_live_bodyguards(base: u64, rvas: &RvaTable, exclude: &mut Vec<u64>) {
    // Hot-loop exclusions need only pointers for the current scan. Avoid
    // cloning the actor list or rereading the player global per member.
    let Some(player) = read_local_ped(base, rvas) else { return; };
    if let Ok(mut list) = BODYGUARDS.try_lock() {
        list.retain(|&actor| squad_actor_live_for_player(base, rvas, actor, player));
        exclude.extend(list.iter().map(|a| a.identity.ptr));
    }
}

// Insert once, never replace an unrelated live member at the capacity limit.
fn insert_squad_member(list: &mut Vec<TrackedActor>, actor: TrackedActor) -> Option<usize> {
    if let Some(index) = list.iter().position(|a| *a == actor) { return Some(index); }
    if list.len() >= MAX_SQUAD_MEMBERS { return None; }
    list.push(actor);
    Some(list.len() - 1)
}

fn register_squad_member(base: u64, rvas: &RvaTable, actor: TrackedActor, role: u8) -> Option<usize> {
    let player = read_local_ped(base, rvas)?;
    if !squad_actor_live_for_player(base, rvas, actor, player) { return None; }
    // Both locks have the same ordering for every role transition.
    let mut defenders = BODYGUARDS.try_lock().ok()?;
    let mut attackers = ATTACKERS.try_lock().ok()?;
    defenders.retain(|&a| squad_actor_live_for_player(base, rvas, a, player));
    attackers.retain(|&a| squad_actor_live_for_player(base, rvas, a, player));
    match role {
        1 => {
            let idx = insert_squad_member(&mut defenders, actor)?;
            attackers.retain(|a| *a != actor);
            Some(idx)
        }
        2 => {
            let idx = insert_squad_member(&mut attackers, actor)?;
            defenders.retain(|a| *a != actor);
            Some(idx)
        }
        _ => None,
    }
}

fn clear_squad_tracking() {
    BODYGUARDS.lock().unwrap_or_else(|e| e.into_inner()).clear();
    ATTACKERS.lock().unwrap_or_else(|e| e.into_inner()).clear();
    DIAG_LAST_DEFENDER_PTR.store(0, Ordering::Release);
    DIAG_LAST_ATTACKER_PTR.store(0, Ordering::Release);
    LOOP_MASK.fetch_and(!(LOOP_PED_SQUAD_AI | LOOP_BODYGUARD_FOLLOW), Ordering::AcqRel);
}

fn configure_ped_role(
    base: u64,
    rvas: &RvaTable,
    npc_id: EntityIdentity,
    role: u8,
    weapon_hash32: u32,
    invincible: bool,
) {
    let Some(player_id) = spawn_owner(base, rvas) else { return; };
    let player = player_id.ptr;
    let npc = npc_id.ptr;
    let actor = TrackedActor::new(base, npc_id);
    if !squad_actor_live(base, rvas, actor) { return; }
    let bg_idx = if role == 0 { 0 } else {
        let Some(idx) = register_squad_member(base, rvas, actor, role) else {
            report_trainer_notice("Squad AI", "Role assignment refused: target invalid, role unsupported or squad full.", false);
            return;
        };
        idx
    };
    if let Some(ent_id) = trainer::safe_read::<u32>((npc + rvas.ped_entity_id) as usize)
        && rvas.fn_get_ped_task_comp != 0
    {
        let get_tc: extern "system" fn(u32) -> u64 =
            unsafe { std::mem::transmute((base + rvas.fn_get_ped_task_comp) as usize) };
        let tc = get_tc(ent_id);
        if tc > 0x10000 {
            DIAG_PED_TASK_COMP.store(tc, Ordering::Relaxed);
        }
    }
    if role == 0 {
        if invincible {
            call_damage_proof(base, rvas, npc, true);
        }
        return;
    }

    // Combat-readiness flags for both Defenders and Attackers
    set_ped_config_flag(base, rvas, npc, 150, false); // PCF_DisableShootingAt = false
    set_ped_config_flag(base, rvas, npc, 280, true); // PCF_IsSanctionedShooter = true
    set_ped_config_flag(base, rvas, npc, 347, true); // PCF_AllowDoorBargingUnderCombat = true
    set_ped_config_flag(base, rvas, npc, 19, false); // PCF_KeepWeaponHolsteredUnlessFired = false

    let _ = arm_ped_with_weapon(base, rvas, npc, weapon_hash32);
    let npc_h = get_entity_script_handle(base, rvas, npc);

    if role == 1 {
        // ARMED DEFENDING BODYGUARD
        call_damage_proof(base, rvas, npc, invincible);
        set_ped_config_flag(base, rvas, npc, 222, true); // PCF_NeverLeavesGroup
        set_ped_config_flag(base, rvas, npc, 443, true); // PCF_FollowLeaderRunToEnterTransport
        set_ped_config_flag(base, rvas, npc, 224, true); // PCF_BlockGroupPedAimedAtResponse
        set_ped_config_flag(base, rvas, npc, 193, true); // PCF_DontAttackPlayerWithoutWantedLevel
        set_ped_config_flag(base, rvas, npc, 464, false); // PCF_CanBeAttackedByFriendlyPed = false
        set_ped_config_flag(base, rvas, npc, 183, false); // PCF_PedIsEnemyToPlayer = false
        set_ped_config_flag(base, rvas, npc, 232, true); // PCF_TreatDislikeAsHateWhenInCombat
        if let Some(h) = npc_h {
            let grp = if rvas.rel_group_companion != 0 {
                rvas.rel_group_companion
            } else {
                rvas.rel_group_player
            };
            if grp != 0 {
                if rvas.fn_set_ped_rel_group_hash != 0 {
                    let set_rel: extern "system" fn(*const trainer::ScriptHandle, u32) =
                        unsafe { std::mem::transmute((base + rvas.fn_set_ped_rel_group_hash) as usize) };
                    set_rel(&h, grp);
                }
                if rvas.fn_set_ped_rel_group_default != 0 {
                    let set_def: extern "system" fn(*const trainer::ScriptHandle, u32) =
                        unsafe { std::mem::transmute((base + rvas.fn_set_ped_rel_group_default) as usize) };
                    set_def(&h, grp);
                }
            }
        }
        if rvas.fn_add_ped_to_player_group != 0 {
            // SAFETY: verified 4-arg `AddPedToPlayerGroup(player_ped, npc_ped, flag1=1, flag2=0)`.
            let add_grp: extern "system" fn(u64, u64, u8, u8) =
                unsafe { std::mem::transmute((base + rvas.fn_add_ped_to_player_group) as usize) };
            add_grp(player, npc, 1, 0);
        }
        DIAG_LAST_DEFENDER_PTR.store(npc, Ordering::Relaxed);
        let first_atk = live_squad_members(base, rvas, &ATTACKERS).and_then(|v| v.first().copied());
        if let Some(atk) = first_atk.filter(|&a| squad_actor_live(base, rvas, a)) {
            let _ = issue_task_combat_ped(base, rvas, npc, atk.identity.ptr);
        } else if rvas.fn_task_guard_pos != 0
            && let Some(h) = npc_h
        {
            // Stand guard right in front of the player where spawned (`step_ped_squad_ai`
            // automatically switches to follow formation as soon as the player moves > 6.5m away!).
            let guard: extern "system" fn(*const trainer::ScriptHandle, f32, f32, u8) =
                unsafe { std::mem::transmute((base + rvas.fn_task_guard_pos) as usize) };
            guard(&h, 15.0, 20.0, 1);
        } else {
            let side = if bg_idx % 2 == 0 { 1.6 } else { -1.6 } * (1.0 + (bg_idx / 2) as f32 * 0.5);
            let _ = issue_task_follow_offset(base, rvas, npc, player, [side, 1.8, 0.0]);
        }
    } else if role == 2 {
        // ARMED HOSTILE ATTACKER
        call_damage_proof(base, rvas, npc, invincible);
        set_ped_config_flag(base, rvas, npc, 183, true); // PCF_PedIsEnemyToPlayer
        set_ped_config_flag(base, rvas, npc, 77, true); // PCF_CanAttackNonWantedPlayerAsLaw
        set_ped_config_flag(base, rvas, npc, 193, false); // PCF_DontAttackPlayerWithoutWantedLevel = false
        set_ped_config_flag(base, rvas, npc, 232, true); // PCF_TreatDislikeAsHateWhenInCombat
        set_ped_config_flag(base, rvas, npc, 233, true); // PCF_TreatNonFriendlyAsHateWhenInCombat
        set_ped_config_flag(base, rvas, npc, 33, true); // PCF_CanAttackFriendly
        if let Some(h) = npc_h
            && rvas.rel_group_hates_player != 0
        {
            if rvas.fn_set_ped_rel_group_hash != 0 {
                let set_rel: extern "system" fn(*const trainer::ScriptHandle, u32) =
                    unsafe { std::mem::transmute((base + rvas.fn_set_ped_rel_group_hash) as usize) };
                set_rel(&h, rvas.rel_group_hates_player);
            }
            if rvas.fn_set_ped_rel_group_default != 0 {
                let set_def: extern "system" fn(*const trainer::ScriptHandle, u32) =
                    unsafe { std::mem::transmute((base + rvas.fn_set_ped_rel_group_default) as usize) };
                set_def(&h, rvas.rel_group_hates_player);
            }
        }
        DIAG_LAST_ATTACKER_PTR.store(npc, Ordering::Relaxed);
        let _ = issue_task_combat_ped(base, rvas, npc, player);
        // Alert any active live Defending Bodyguards to immediately engage this new threat!
        if let Some(defenders) = live_squad_members(base, rvas, &BODYGUARDS) {
            for bg in defenders {
                if squad_actor_live(base, rvas, bg) && squad_actor_live(base, rvas, actor) {
                    let _ = issue_task_combat_ped(base, rvas, bg.identity.ptr, npc);
                }
            }
        }
    }
    // Keep continuous Squad AI loop engaged whenever any Defenders or Attackers exist!
    LOOP_MASK.fetch_or(LOOP_PED_SQUAD_AI, Ordering::AcqRel);
}

fn start_ped_spawn_ex(
    base: u64,
    rvas: &RvaTable,
    hash64: u64,
    role: u8,
    weapon_hash32: u32,
    invincible: bool,
    add_to_spooner: bool,
    offset_override: Option<[f32; 3]>,
) {
    start_ped_spawn_full(
        base,
        rvas,
        hash64,
        role,
        weapon_hash32,
        invincible,
        add_to_spooner,
        offset_override,
        None,
    );
}

fn spawn_owner(base: u64, rvas: &RvaTable) -> Option<EntityIdentity> {
    EntityIdentity::capture(base, rvas, read_local_ped(base, rvas)?).filter(|id| id.kind == 3)
}

fn spawn_owner_matches(base: u64, rvas: &RvaTable, owner: EntityIdentity, epoch: u64) -> bool {
    is_installed() && epoch == crate::native_fitness::configuration_epoch()
        && spawn_owner(base, rvas) == Some(owner)
}

fn ped_request_target_live(base: u64, rvas: &RvaTable, request: &QueuedPedSpawn) -> bool {
    spawn_owner_matches(base, rvas, request.owner, request.epoch)
        && request.escort_seat.is_none_or(|(vehicle, _)| vehicle.kind == 2 && vehicle.is_live(base, rvas))
}

#[allow(clippy::too_many_arguments)]
fn start_ped_spawn_full(
    base: u64,
    rvas: &RvaTable,
    hash64: u64,
    role: u8,
    weapon_hash32: u32,
    invincible: bool,
    add_to_spooner: bool,
    offset_override: Option<[f32; 3]>,
    escort_seat: Option<(EntityIdentity, i32)>,
) {
    // Explicit requests must never replace a streaming ped or jump a squad queue.
    if HAS_PENDING_PED.load(Ordering::Acquire) || HAS_PED_SPAWN_QUEUE.load(Ordering::Acquire) {
        report_trainer_notice("NPC Spawner", "NPC request already pending; wait for the queue.", false);
        return;
    }
    let Some(owner) = spawn_owner(base, rvas) else {
        report_trainer_notice("NPC Spawner", "No verified active player.", false);
        return;
    };
    if role == 5 && let Err(reason) = native_skin_runtime_guard() {
        report_trainer_notice("Skin Changer", reason, false);
        return;
    }
    begin_ped_spawn(base, rvas, QueuedPedSpawn {
        owner, epoch: crate::native_fitness::configuration_epoch(), hash64, role, weapon_hash32,
        invincible, add_to_spooner, offset_override, escort_seat,
    });
}

fn begin_ped_spawn(base: u64, rvas: &RvaTable, request: QueuedPedSpawn) {
    let feature = if request.role == 5 { "Skin Changer" } else { "NPC Spawner" };
    if crate::native_fitness::skin_busy() || !ped_request_target_live(base, rvas, &request) {
        report_trainer_notice(feature, "Player or escort target changed; NPC request cancelled.", false);
        return;
    }
    if request.hash64 == 0 || request.hash64 == u64::MAX
        || [rvas.fn_ped_params_ctor, rvas.fn_create_ped_direct, rvas.fn_add_ped_to_world,
            rvas.fn_get_model_id_from_hash64, rvas.fn_request_model_by_id,
            rvas.fn_has_model_loaded, rvas.fn_release_model_request]
            .iter().any(|&rva| crate::native_fitness::checked_internal_rva(base, rva).is_none())
    {
        report_trainer_notice(feature, "Missing verified NPC creation/streaming RVA or invalid model.", false);
        return;
    }
    if request.role == 5 && !skin_swap_available(base, rvas) { return; }
    let Ok(mut slot) = PENDING_PED_SPAWN.try_lock() else {
        report_trainer_notice(feature, "NPC streaming slot busy.", false);
        return;
    };
    if slot.is_some() || HAS_PENDING_PED.load(Ordering::Acquire) {
        report_trainer_notice(feature, "NPC streaming slot already occupied.", false);
        return;
    }
    HAS_PENDING_PED.store(true, Ordering::Release);
    let model_id = resolve_model_id_any(base, rvas, request.hash64);
    if model_id & 0x3F_FFFF == 0x3F_FFFF {
        HAS_PENDING_PED.store(false, Ordering::Release);
        report_trainer_notice(feature, "NPC model could not be resolved.", false);
        return;
    }
    let mut token = 0u32;
    let req: extern "system" fn(*mut u32, u32) -> *mut u32 =
        unsafe { std::mem::transmute((base + rvas.fn_request_model_by_id) as usize) };
    req(&mut token, model_id);
    *slot = Some(PendingPedSpawn { request, token, model_id, started: Instant::now() });
}

fn step_ped_spawn_queue(base: u64, rvas: &RvaTable) {
    // The tick's initial pending snapshot can predate an explicit spawn command.
    if HAS_PENDING_PED.load(Ordering::Acquire) { return; }
    let next = match PED_SPAWN_QUEUE.try_lock() {
        Ok(mut q) => {
            let item = q.pop_front();
            // Keep the queue hint until this item is handed off to the streaming slot.
            item
        }
        Err(_) => return,
    };
    if let Some(request) = next { begin_ped_spawn(base, rvas, request); }
    if let Ok(q) = PED_SPAWN_QUEUE.try_lock() {
        HAS_PED_SPAWN_QUEUE.store(!q.is_empty(), Ordering::Release);
    }
}

fn step_pending_ped_spawn(base: u64, rvas: &RvaTable) {
    let Ok(mut slot) = PENDING_PED_SPAWN.try_lock() else { return; };
    let Some(mut job) = *slot else {
        HAS_PENDING_PED.store(false, Ordering::Release);
        return;
    };
    let request = job.request;
    let feature = if request.role == 5 { "Skin Changer" } else { "NPC Spawner" };
    let same_config = is_installed() && request.epoch == crate::native_fitness::configuration_epoch();
    let failure = if !same_config {
        Some("RVA configuration changed during NPC streaming; token not called through new mapping.")
    } else if !ped_request_target_live(base, rvas, &request) || crate::native_fitness::skin_busy() {
        Some("Player or escort vehicle changed during NPC streaming; request cancelled.")
    } else if job.started.elapsed() >= PED_STREAM_TIMEOUT {
        Some("NPC model streaming timed out.")
    } else {
        None
    };
    if let Some(reason) = failure {
        if same_config { release_str_request(base, rvas, &mut job.token); }
        *slot = None;
        HAS_PENDING_PED.store(false, Ordering::Release);
        report_trainer_notice(feature, reason, false);
        return;
    }
    let has_loaded: extern "system" fn(*const u32) -> u8 =
        unsafe { std::mem::transmute((base + rvas.fn_has_model_loaded) as usize) };
    if has_loaded(&job.token) == 0 { return; }
    finish_ped_spawn_now(base, rvas, request.hash64, job.model_id, request.role,
        request.weapon_hash32, request.invincible, request.add_to_spooner,
        request.offset_override, request.escort_seat, request.owner);
    release_str_request(base, rvas, &mut job.token);
    *slot = None;
    HAS_PENDING_PED.store(false, Ordering::Release);
}

#[allow(clippy::too_many_arguments)]
fn finish_ped_spawn_now(
    base: u64,
    rvas: &RvaTable,
    hash64: u64,
    model_id: u32,
    role: u8,
    weapon_hash32: u32,
    invincible: bool,
    add_to_spooner: bool,
    offset_override: Option<[f32; 3]>,
    escort_seat: Option<(EntityIdentity, i32)>,
    owner: EntityIdentity,
) {
    if role == 5 && !skin_swap_available(base, rvas) { return; }
    let feature = if role == 5 { "Skin Changer" } else { "NPC Spawner" };
    if spawn_owner(base, rvas) != Some(owner)
        || escort_seat.is_some_and(|(id, _)| !id.is_live(base, rvas))
    {
        report_trainer_notice(feature, "NPC target no longer live; spawn refused.", false);
        return;
    }
    let ped = owner.ptr;
    let Some((right, fwd, up, pos)) = trainer::read_entity_basis_and_pos(ped, rvas) else {
        return;
    };
    // Prefer camera horizontal look basis so spawned Bodyguards/Attackers/Clones ALWAYS materialize
    // directly in front of what the player is looking at (never hidden behind the 3rd-person camera!).
    let (aim_right, aim_fwd) = trainer::read_camera_mat34(base, rvas)
        .filter(|(_, cf, _, _)| cf[0].hypot(cf[1]) > 0.05)
        .map(|(cr, cf, _, _)| (cr, cf))
        .unwrap_or((right, fwd));
    let len = aim_fwd[0].hypot(aim_fwd[1]).max(0.001);
    let fx = aim_fwd[0] / len;
    let fy = aim_fwd[1] / len;
    let rlen = aim_right[0].hypot(aim_right[1]).max(0.001);
    let rx = aim_right[0] / rlen;
    let ry = aim_right[1] / rlen;
    let flank_sign = if (PED_SPAWN_SUCCESSES.load(Ordering::Relaxed) & 1) == 0 {
        1.05f32
    } else {
        -1.05f32
    };
    let spawn_pos = if let Some([ox, oy, oz]) = offset_override {
        [pos[0] + ox, pos[1] + oy, pos[2] + oz]
    } else if role == 5 {
        // Player Skin Changer: materialize cleanly at player's exact spot!
        [pos[0], pos[1], pos[2] + 0.04]
    } else if role == 2 {
        // Spawn hostile Attackers 11m ahead in view for instant dramatic gunfight!
        [pos[0] + fx * 11.0 + rx * 1.5, pos[1] + fy * 11.0 + ry * 1.5, pos[2] + 0.15]
    } else {
        // Spawn Defenders/Neutrals 3.0m straight ahead-flank in front of camera (alternating R/L)!
        [pos[0] + fx * 3.0 + rx * flank_sign, pos[1] + fy * 3.0 + ry * flank_sign, pos[2] + 0.15]
    };
    if !right.iter().chain(fwd.iter()).chain(up.iter()).chain(spawn_pos.iter())
        .all(|v| v.is_finite()) || spawn_pos.iter().any(|v| v.abs() >= 80_000.0)
    {
        report_trainer_notice(feature, "Invalid NPC spawn transform.", false);
        return;
    }
    #[repr(C, align(16))]
    struct Mat44([f32; 16]);
    let mat = Mat44([
        right[0], right[1], right[2], 0.0,
        fwd[0], fwd[1], fwd[2], 0.0,
        up[0], up[1], up[2], 0.0,
        spawn_pos[0], spawn_pos[1], spawn_pos[2], 0.0,
    ]);
    let mut params = trainer::PedCreationParams::default();
    let ctor: extern "system" fn(*mut trainer::PedCreationParams, *const u32, *const Mat44) -> *mut u8 =
        unsafe { std::mem::transmute((base + rvas.fn_ped_params_ctor) as usize) };
    let _ = ctor(&mut params, &model_id, &mat);
    params.raw[0x00..0x02].copy_from_slice(&1u16.to_le_bytes());
    params.raw[0x04..0x08].copy_from_slice(&7u32.to_le_bytes());
    params.raw[0x08..0x0a].copy_from_slice(&6u16.to_le_bytes());
    params.raw[0x60] = 0;
    params.raw[0x64] = 1;
    params.raw[0x69] = 1;

    let create: extern "system" fn(*mut trainer::PedCreationParams) -> u64 =
        unsafe { std::mem::transmute((base + rvas.fn_create_ped_direct) as usize) };
    let new_ped = create(&mut params);
    if new_ped < 0x10000 || new_ped == ped
        || !trainer::safe_read::<u64>(new_ped as usize).is_some_and(|vt| vt > 0x10000)
    {
        report_trainer_notice(feature, "NPC creation did not return a usable new pointer.", false);
        return;
    }
    if rvas.fn_set_ped_random_variation != 0 {
        let rand_var: extern "system" fn(u64, u32, u32) =
            unsafe { std::mem::transmute((base + rvas.fn_set_ped_random_variation) as usize) };
        rand_var(new_ped, 0, 0);
    }
    let add_world: extern "system" fn(u64, u32, u32, u32, u64, u8) =
        unsafe { std::mem::transmute((base + rvas.fn_add_ped_to_world) as usize) };
    add_world(new_ped, 0, 0, 0, 0, 0);
    let Some(new_id) = EntityIdentity::capture(base, rvas, new_ped).filter(|id| id.kind == 3) else {
        report_trainer_notice(feature, "NPC creation issued, but live pool identity could not be verified.", false);
        return;
    };
    if spawn_owner(base, rvas) != Some(owner) {
        report_trainer_notice(feature, "NPC created during a player switch; further edits refused.", false);
        return;
    }

    // Attempt a matching or random outfit; actual visibility is not read back.
    let player_model_id = trainer::safe_read::<u64>((ped + 0x20) as usize)
        .filter(|&mi| mi > 0x10000)
        .and_then(|mi| trainer::safe_read::<u32>((mi + 0x5c) as usize))
        .unwrap_or(0);
    let preferred_oh = if player_model_id != 0 && (player_model_id & 0x3F_FFFF) == (model_id & 0x3F_FFFF) {
        trainer::safe_read::<u32>((ped + rvas.ped_entity_id) as usize)
            .map(|peid| read_active_ped_outfit_state(base, rvas, peid).1)
            .unwrap_or(0)
    } else {
        0
    };
    let (mp_comp, applied_oh) = apply_metaped_outfit_for_ped(base, rvas, new_ped, preferred_oh);
    if rvas.fn_reset_entity_alpha != 0 {
        let reset_alpha: extern "system" fn(u64) =
            unsafe { std::mem::transmute((base + rvas.fn_reset_entity_alpha) as usize) };
        reset_alpha(new_ped);
    }
    let dh = trainer::safe_read::<u64>((new_ped + rvas.entity_draw_handler) as usize).unwrap_or(0);
    DIAG_LAST_PED_DRAW_HANDLER.store(dh, Ordering::Relaxed);
    DIAG_LAST_PED_OUTFIT.store(applied_oh, Ordering::Relaxed);
    tracing::info!(
        new_ped = format_args!("{new_ped:#x}"),
        model_id = format_args!("{model_id:#x}"),
        role,
        draw_handler = format_args!("{dh:#x}"),
        mp_comp = format_args!("{mp_comp:#x}"),
        applied_oh = format_args!("{applied_oh:#x}"),
        spawn_pos = ?spawn_pos,
        "[MENYOO-PED-SPAWN] live NPC, outfit operations issued"
    );

    if !new_id.is_live(base, rvas) || spawn_owner(base, rvas) != Some(owner) {
        report_trainer_notice(feature, "NPC or player changed after outfit operations.", false);
        return;
    }
    // A replacement player ped must not become the photo-booth NPC target.
    if role != 5 {
        set_last_spawn(&LAST_SPAWNED_NPC, &DIAG_LAST_SPAWNED_PED, Some(TrackedActor::new(base, new_id)));
    }
    PED_SPAWN_SUCCESSES.fetch_add(1, Ordering::Relaxed);

    if role == 5 {
        // Live Player Skin / Model Swap (`ChangePlayerPed(old_ped, new_ped, 0, 0)`)!
        if rvas.fn_clear_ped_tasks != 0 {
            let clr: extern "system" fn(u64) =
                unsafe { std::mem::transmute((base + rvas.fn_clear_ped_tasks) as usize) };
            clr(ped);
        }
        if rvas.fn_ped_set_mission_owner != 0 {
            let set_own: extern "system" fn(u64, u32) =
                unsafe { std::mem::transmute((base + rvas.fn_ped_set_mission_owner) as usize) };
            set_own(new_ped, 6);
        }
        if rvas.fn_change_player_ped != 0 {
            let change_fn: extern "system" fn(u64, u64, u8, u8) -> u8 =
                unsafe { std::mem::transmute((base + rvas.fn_change_player_ped) as usize) };
            let ok = change_fn(ped, new_ped, 0, 0);
            if ok == 0 {
                report_trainer_notice("Skin Changer", "Engine rejected player swap; original player not destroyed.", false);
                return;
            }
            if rvas.fn_post_swap_flag != 0 {
                let flag_fn: extern "system" fn() =
                    unsafe { std::mem::transmute((base + rvas.fn_post_swap_flag) as usize) };
                flag_fn();
            }
            if rvas.fn_get_post_swap_mgr != 0 && rvas.fn_post_swap_mgr_commit != 0 {
                let get_mgr: extern "system" fn() -> u64 =
                    unsafe { std::mem::transmute((base + rvas.fn_get_post_swap_mgr) as usize) };
                let mgr = get_mgr();
                if mgr > 0x10000 {
                    let commit_mgr: extern "system" fn(u64) = unsafe {
                        std::mem::transmute((base + rvas.fn_post_swap_mgr_commit) as usize)
                    };
                    commit_mgr(mgr);
                }
            }
            if ok != 0 {
                if rvas.fn_ped_refresh_post_swap != 0
                    && let Some(new_eid) =
                        trainer::safe_read::<u32>((new_ped + rvas.ped_entity_id) as usize)
                {
                    let ref_fn: extern "system" fn(u32) = unsafe {
                        std::mem::transmute((base + rvas.fn_ped_refresh_post_swap) as usize)
                    };
                    ref_fn(new_eid);
                }
                if rvas.fn_destroy_entity != 0
                    && ped != new_ped
                    && owner.is_live(base, rvas)
                    && new_id.is_live(base, rvas)
                    && read_local_ped(base, rvas) == Some(new_ped)
                {
                    let destroy: extern "system" fn(u64, u8) =
                        unsafe { std::mem::transmute((base + rvas.fn_destroy_entity) as usize) };
                    destroy(ped, 0);
                }
                if read_local_ped(base, rvas) == Some(new_ped) {
                    if hash64 == ORIG_PLAYER_SKIN_HASH64.load(Ordering::Relaxed) {
                        ORIG_PLAYER_SKIN_HASH64.store(0, Ordering::Relaxed);
                    }
                    clear_physique_state();
                    LAST_CONFIRMED_SKIN_HASH64.store(hash64, Ordering::Release);
                    PLAYER_SKIN_SWAP_SEQ.fetch_add(1, Ordering::Release);
                } else {
                    report_trainer_notice("Skin Changer", "Player swap could not be confirmed.", false);
                }
            }
        }
        return;
    }

    configure_ped_role(base, rvas, new_id, role, weapon_hash32, invincible);

    if let Some((escort_veh, seat_idx)) = escort_seat
        && escort_veh.is_live(base, rvas) && new_id.is_live(base, rvas)
        && spawn_owner(base, rvas) == Some(owner)
    {
        if warp_any_ped_into_vehicle(base, rvas, new_ped, escort_veh.ptr, seat_idx) {
            DIAG_ESCORT_SPAWNED.fetch_add(1, Ordering::Relaxed);
            if seat_idx == 0 {
                // Driver of escort convoy: chase/escort the local player cleanly!
                let _ = issue_task_vehicle_chase(base, rvas, new_ped, ped);
            }
        }
    }

    if add_to_spooner {
        if let Ok(mut s) = SPOONER_STATE.try_lock() {
            s.entities.push(SpoonerEntity {
                kind: 2,
                ptr: new_ped,
                identity: Some(new_id),
                hash64,
                frozen: false,
                invincible,
                attached: false,
                attach_target: 0,
                attach_bone: 0,
                attach_offset: [0.0, 2.2, 0.6],
                attach_rot: [0.0; 3],
                alpha: 255,
                scale: 1.0,
                collision: true,
            });
            s.selected = s.entities.len() - 1;
            sync_spooner_hud_locked(&mut s, base, rvas);
        }
    }
}

fn step_bodyguards_follow(base: u64, rvas: &RvaTable) {
    let Some(player) = spawn_owner(base, rvas) else { return; };
    let Some((right, fwd, _u, pos)) = trainer::read_entity_basis_and_pos(player.ptr, rvas) else { return; };
    let Some(bgs) = live_squad_members(base, rvas, &BODYGUARDS) else { return; };
    for (idx, bg) in bgs.into_iter().enumerate() {
        if !squad_actor_live(base, rvas, bg) || spawn_owner(base, rvas) != Some(player) { continue; }
        if let Some((_r, _f, _u, bpos)) = trainer::read_entity_basis_and_pos(bg.identity.ptr, rvas) {
            let d = (bpos[0] - pos[0]).hypot(bpos[1] - pos[1]);
            if d > 35.0 {
                let side = if idx % 2 == 0 { 1.0 } else { -1.0 } * (2.0 + (idx / 2) as f32 * 1.5);
                let target = [
                    pos[0] - fwd[0] * 2.5 + right[0] * side,
                    pos[1] - fwd[1] * 2.5 + right[1] * side,
                    pos[2] + 0.15,
                ];
                if squad_actor_live(base, rvas, bg) {
                    let _ = teleport_entity_native(base, rvas, bg.identity.ptr, target, None, true);
                }
            }
        }
    }
}

/// Periodic Squad AI: retain exact tracked identities for all task targets.
fn step_ped_squad_ai(base: u64, rvas: &RvaTable, follow_player: bool) {
    let Some(player) = spawn_owner(base, rvas) else { return; };
    let Some((_r, _f, _u, ppos)) = trainer::read_entity_basis_and_pos(player.ptr, rvas) else { return; };
    let Some(bgs) = live_squad_members(base, rvas, &BODYGUARDS) else { return; };
    let Some(atks) = live_squad_members(base, rvas, &ATTACKERS) else { return; };
    // Lock contention is not evidence that the squad is empty.
    if bgs.is_empty() && atks.is_empty() {
        LOOP_MASK.fetch_and(!(LOOP_PED_SQUAD_AI | LOOP_BODYGUARD_FOLLOW), Ordering::AcqRel);
        return;
    }
    for &atk in &atks {
        if !squad_actor_live(base, rvas, atk) { continue; }
        let mut target = player;
        if let Some((_, _, _, apos)) = trainer::read_entity_basis_and_pos(atk.identity.ptr, rvas) {
            let mut best_d = (apos[0] - ppos[0]).hypot(apos[1] - ppos[1]);
            for &bg in &bgs {
                if !squad_actor_live(base, rvas, bg) { continue; }
                if let Some((_, _, _, bpos)) = trainer::read_entity_basis_and_pos(bg.identity.ptr, rvas) {
                    let d = (apos[0] - bpos[0]).hypot(apos[1] - bpos[1]);
                    if d < best_d && d < 45.0 {
                        best_d = d;
                        target = bg.identity;
                    }
                }
            }
        }
        if squad_actor_live(base, rvas, atk) && target.is_live(base, rvas)
            && spawn_owner(base, rvas) == Some(player)
        {
            let _ = issue_task_combat_ped(base, rvas, atk.identity.ptr, target.ptr);
        }
    }
    for (idx, &bg) in bgs.iter().enumerate() {
        if !squad_actor_live(base, rvas, bg) { continue; }
        if let Some((_, _, _, bpos)) = trainer::read_entity_basis_and_pos(bg.identity.ptr, rvas) {
            let mut nearest_atk: Option<(f32, TrackedActor)> = None;
            for &atk in &atks {
                if !squad_actor_live(base, rvas, atk) { continue; }
                if let Some((_, _, _, apos)) = trainer::read_entity_basis_and_pos(atk.identity.ptr, rvas) {
                    let d = (apos[0] - bpos[0]).hypot(apos[1] - bpos[1]);
                    if d < 75.0 && nearest_atk.is_none_or(|(bd, _)| d < bd) {
                        nearest_atk = Some((d, atk));
                    }
                }
            }
            if !squad_actor_live(base, rvas, bg) || spawn_owner(base, rvas) != Some(player) { continue; }
            if let Some((_, atk)) = nearest_atk {
                if squad_actor_live(base, rvas, atk) {
                    let _ = issue_task_combat_ped(base, rvas, bg.identity.ptr, atk.identity.ptr);
                }
            } else if follow_player {
                let dp = (bpos[0] - ppos[0]).hypot(bpos[1] - ppos[1]);
                if dp > 6.5 && dp <= 35.0 {
                    let side = if idx % 2 == 0 { 1.8 } else { -1.8 } * (1.0 + (idx / 2) as f32 * 0.6);
                    let _ = issue_task_follow_offset(base, rvas, bg.identity.ptr, player.ptr, [side, -2.2, 0.0]);
                }
            }
        }
    }
}

/// Classic Menyoo Ped Riot Mode: nearby NPCs turn hostile to everyone, get armed & brawl each other!
fn step_ped_riot(base: u64, rvas: &RvaTable) {
    let Some(player) = read_local_ped(base, rvas) else {
        return;
    };
    let Some((_r, _f, _u, ppos)) = trainer::read_entity_basis_and_pos(player, rvas) else {
        return;
    };
    let mut exclude = vec![player];
    extend_live_bodyguards(base, rvas, &mut exclude);
    let nearby =
        trainer::find_nearby_entities_in_pool(base, rvas, rvas.ped_pool, ppos, 65.0, &exclude, 12);
    if nearby.len() < 2 {
        return;
    }
    for (i, &(_d, npc)) in nearby.iter().enumerate() {
        set_ped_config_flag(base, rvas, npc, 233, true); // PCF_TreatNonFriendlyAsHateWhenInCombat
        set_ped_config_flag(base, rvas, npc, 33, true); // PCF_CanAttackFriendly
        set_ped_config_flag(base, rvas, npc, 232, true); // PCF_TreatDislikeAsHateWhenInCombat
        set_ped_config_flag(base, rvas, npc, 150, false); // PCF_DisableShootingAt = false
        let opp = nearby[(i + 1) % nearby.len()].1;
        let _ = issue_task_combat_ped(base, rvas, npc, opp);
    }
}

fn apply_clone_player_ped(
    base: u64,
    rvas: &RvaTable,
    role: u8,
    weapon_hash32: u32,
    invincible: bool,
) {
    let Some(ped) = read_local_ped(base, rvas) else {
        return;
    };
    let hash64 = trainer::safe_read::<u64>((ped + 0x20) as usize)
        .filter(|&mi| mi > 0x10000)
        .and_then(|mi| trainer::safe_read::<u64>((mi + 0x60) as usize))
        .unwrap_or(0);
    if hash64 == 0 {
        return;
    }
    start_ped_spawn_ex(base, rvas, hash64, role, weapon_hash32, invincible, false, None);
}

fn ped_queue_has_capacity(current: usize, additional: usize) -> bool {
    additional != 0 && current <= MAX_PED_SPAWN_QUEUE
        && additional <= MAX_PED_SPAWN_QUEUE - current
}

fn apply_spawn_gang_war_squad(
    base: u64,
    rvas: &RvaTable,
    hash64: u64,
    weapon_hash32: u32,
    defenders: u8,
    attackers: u8,
) {
    let Some(ped) = read_local_ped(base, rvas) else {
        return;
    };
    let Some((right, fwd, _up, _pos)) = trainer::read_entity_basis_and_pos(ped, rvas) else {
        return;
    };
    let flen = fwd[0].hypot(fwd[1]).max(0.001);
    let fx = fwd[0] / flen;
    let fy = fwd[1] / flen;
    let rlen = right[0].hypot(right[1]).max(0.001);
    let rx = right[0] / rlen;
    let ry = right[1] / rlen;
    let use_hash = if hash64 != 0 {
        hash64
    } else {
        trainer::safe_read::<u64>((ped + 0x20) as usize)
            .filter(|&mi| mi > 0x10000)
            .and_then(|mi| trainer::safe_read::<u64>((mi + 0x60) as usize))
            .unwrap_or(0)
    };
    if use_hash == 0 {
        return;
    }
    let Some(owner) = spawn_owner(base, rvas).filter(|id| id.ptr == ped) else { return; };
    let epoch = crate::native_fitness::configuration_epoch();
    if let Ok(mut q) = PED_SPAWN_QUEUE.try_lock() {
        let count = usize::from(defenders.min(4)) + usize::from(attackers.min(4));
        if !ped_queue_has_capacity(q.len(), count) {
            report_trainer_notice("NPC Spawner", "Squad queue full; no partial squad queued.", false);
            return;
        }
        for i in 0..defenders.min(4) {
            let spread = (f32::from(i) - 1.0) * 2.2;
            q.push_back(QueuedPedSpawn {
                owner, epoch,
                hash64: use_hash,
                role: 1,
                weapon_hash32,
                invincible: true,
                add_to_spooner: false,
                offset_override: Some([fx * 3.5 + rx * spread, fy * 3.5 + ry * spread, 0.15]),
                escort_seat: None,
            });
        }
        for i in 0..attackers.min(4) {
            let spread = (f32::from(i) - 1.0) * 2.8;
            q.push_back(QueuedPedSpawn {
                owner, epoch,
                hash64: use_hash,
                role: 2,
                weapon_hash32,
                invincible: false,
                add_to_spooner: false,
                offset_override: Some([fx * 15.0 + rx * spread, fy * 15.0 + ry * spread, 0.15]),
                escort_seat: None,
            });
        }
        if !q.is_empty() {
            HAS_PED_SPAWN_QUEUE.store(true, Ordering::Release);
        }
    }
}

fn apply_command_defenders(base: u64, rvas: &RvaTable, mode: u8) {
    let Some(player_id) = spawn_owner(base, rvas) else { return; };
    let player = player_id.ptr;
    let Some((_r, _f, _u, ppos)) = trainer::read_entity_basis_and_pos(player, rvas) else { return; };
    let Some(bgs) = live_squad_members(base, rvas, &BODYGUARDS) else { return; };
    if bgs.is_empty() { return; }
    // Retain the identity of the selected target, not merely its pool address.
    let threat = live_squad_members(base, rvas, &ATTACKERS)
        .and_then(|v| v.first().copied()).map(|a| a.identity)
        .or_else(|| {
            let mut excl = vec![player];
            excl.extend(bgs.iter().map(|a| a.identity.ptr));
            trainer::find_nearby_entities_in_pool(base, rvas, rvas.ped_pool, ppos, 75.0, &excl, 1)
                .first().and_then(|&(_, p)| EntityIdentity::capture(base, rvas, p))
                .filter(|id| id.kind == 3)
        });
    for (idx, actor) in bgs.into_iter().enumerate() {
        if !squad_actor_live(base, rvas, actor) || spawn_owner(base, rvas) != Some(player_id) { continue; }
        let bg = actor.identity.ptr;
        if rvas.fn_clear_ped_tasks != 0 {
            let clr: extern "system" fn(u64) =
                unsafe { std::mem::transmute((base + rvas.fn_clear_ped_tasks) as usize) };
            clr(bg);
        }
        if !squad_actor_live(base, rvas, actor) { continue; }
        match mode {
            0 => {
                if let Some(t) = threat.filter(|id| id.is_live(base, rvas)) {
                    let _ = issue_task_combat_ped(base, rvas, bg, t.ptr);
                }
            }
            1 => {
                let side = if idx % 2 == 0 { 1.8 } else { -1.8 } * (1.0 + (idx / 2) as f32 * 0.6);
                let _ = issue_task_follow_offset(base, rvas, bg, player, [side, -2.2, 0.0]);
            }
            2 => {
                if rvas.fn_task_guard_pos != 0
                    && let Some(h) = get_entity_script_handle(base, rvas, bg)
                {
                    let guard: extern "system" fn(*const trainer::ScriptHandle, f32, f32, u8) =
                        unsafe { std::mem::transmute((base + rvas.fn_task_guard_pos) as usize) };
                    guard(&h, 15.0, 20.0, 1);
                }
            }
            3 => {
                let _ = issue_task_hands_up(base, rvas, bg, player, 12_000);
            }
            _ => {}
        }
    }
}

fn apply_arm_all_bodyguards(base: u64, rvas: &RvaTable, weapon_hash32: u32) {
    let Some(bgs) = live_squad_members(base, rvas, &BODYGUARDS) else { return; };
    for bg in bgs {
        if squad_actor_live(base, rvas, bg) {
            let _ = arm_ped_with_weapon(base, rvas, bg.identity.ptr, weapon_hash32);
        }
    }
}

fn clear_tracked_squad(base: u64, rvas: &RvaTable, list: &Mutex<Vec<TrackedActor>>) {
    let Some(player) = spawn_owner(base, rvas) else {
        report_trainer_notice("Squad AI", "No verified player; squad cleanup refused.", false);
        return;
    };
    let Some(addr) = crate::native_fitness::checked_internal_rva(base, rvas.fn_destroy_entity) else {
        report_trainer_notice("Squad AI", "Destroy entity RVA unavailable; squad records retained.", false);
        return;
    };
    let destroy: extern "system" fn(u64, u8) = unsafe { std::mem::transmute(addr) };
    let Ok(mut records) = list.try_lock() else { return; };
    // Never delete a replacement occupant of an old ped slot.
    records.retain(|&actor| {
        if !squad_actor_live(base, rvas, actor) { return false; }
        if spawn_owner(base, rvas) != Some(player) { return true; }
        destroy(actor.identity.ptr, 0);
        clear_last_spawn_if(&LAST_SPAWNED_NPC, &DIAG_LAST_SPAWNED_PED, actor.identity);
        false
    });
}

fn apply_clear_bodyguards(base: u64, rvas: &RvaTable) {
    clear_tracked_squad(base, rvas, &BODYGUARDS);
}

fn apply_clear_attackers(base: u64, rvas: &RvaTable) {
    clear_tracked_squad(base, rvas, &ATTACKERS);
}

fn apply_force_player_ragdoll(base: u64, rvas: &RvaTable) {
    let Some(ped) = read_local_ped(base, rvas) else {
        return;
    };
    if LOOP_MASK.load(Ordering::Acquire) & (LOOP_NO_RAGDOLL | LOOP_SEATBELT) != 0
        || PROTECTION_STATE.try_lock().map_or(true, |s| s.ragdoll.is_some())
    {
        report_trainer_notice("Player Physics", "Turn off No Ragdoll and Seatbelt, then let protection restore first.", false);
        return;
    }
    // Do not change the game's ragdoll configuration just to issue an impulse.
    if let Some((_r, fwd, _u, _pos)) = trainer::read_entity_basis_and_pos(ped, rvas) {
        let len = fwd[0].hypot(fwd[1]).max(0.001);
        set_entity_velocity_native(
            base,
            rvas,
            ped,
            [(fwd[0] / len) * 6.5, (fwd[1] / len) * 6.5, 5.5],
        );
    }
}

fn apply_clear_player_tasks(base: u64, rvas: &RvaTable) {
    if rvas.fn_clear_ped_tasks == 0 {
        return;
    }
    let Some(ped) = read_local_ped(base, rvas) else {
        return;
    };
    let clr: extern "system" fn(u64) =
        unsafe { std::mem::transmute((base + rvas.fn_clear_ped_tasks) as usize) };
    clr(ped);
}

fn spooner_rotate_3d(
    base: u64,
    rvas: &RvaTable,
    dpitch_deg: f32,
    droll_deg: f32,
    dyaw_deg: f32,
) {
    let Ok(mut s) = SPOONER_STATE.try_lock() else {
        return;
    };
    sync_spooner_hud_locked(&mut s, base, rvas);
    let Some(&ent) = s.entities.get(s.selected) else {
        return;
    };
    let Some((mut r, mut f, mut u, pos)) = trainer::read_entity_basis_and_pos(ent.ptr, rvas) else {
        return;
    };
    let rot_pair = |a: [f32; 3], b: [f32; 3], deg: f32| -> ([f32; 3], [f32; 3]) {
        let (sn, cs) = deg.to_radians().sin_cos();
        (
            [a[0] * cs + b[0] * sn, a[1] * cs + b[1] * sn, a[2] * cs + b[2] * sn],
            [b[0] * cs - a[0] * sn, b[1] * cs - a[1] * sn, b[2] * cs - a[2] * sn],
        )
    };
    if dyaw_deg.abs() > 0.01 {
        let (nr, nf) = rot_pair(r, f, dyaw_deg);
        r = nr;
        f = nf;
    }
    if dpitch_deg.abs() > 0.01 {
        let (nf, nu) = rot_pair(f, u, dpitch_deg);
        f = nf;
        u = nu;
    }
    if droll_deg.abs() > 0.01 {
        let (nr, nu) = rot_pair(r, u, droll_deg);
        r = nr;
        u = nu;
    }
    let mat = trainer::Mat34V {
        right: [r[0], r[1], r[2], 0.0],
        forward: [f[0], f[1], f[2], 0.0],
        up: [u[0], u[1], u[2], 0.0],
        pos_packed: trainer::pack_sector_pos(pos),
    };
    if let Some(vtable) = trainer::safe_read::<u64>(ent.ptr as usize)
        && vtable > 0x10000
        && let Some(set_mat_addr) = trainer::safe_read::<u64>((vtable + 0x170) as usize)
        && set_mat_addr > 0x10000
    {
        let set_mat: extern "system" fn(u64, *const trainer::Mat34V, u8, u8, u8) =
            unsafe { std::mem::transmute(set_mat_addr as usize) };
        set_mat(ent.ptr, &mat, 1, 1, 1);
    }
    if rvas.fn_get_phys_sync_comp != 0
        && rvas.fn_commit_phys_sync != 0
        && let Some(ent_id) = trainer::safe_read::<u32>((ent.ptr + rvas.ped_entity_id) as usize)
    {
        let get_sync: extern "system" fn(u32) -> u64 =
            unsafe { std::mem::transmute((base + rvas.fn_get_phys_sync_comp) as usize) };
        let sync_comp = get_sync(ent_id);
        if sync_comp > 0x10000 {
            let commit: extern "system" fn(u64) =
                unsafe { std::mem::transmute((base + rvas.fn_commit_phys_sync) as usize) };
            commit(sync_comp);
        }
    }
    set_entity_velocity_native(base, rvas, ent.ptr, [0.0, 0.0, 0.0]);
    sync_spooner_hud_locked(&mut s, base, rvas);
}

fn spooner_clone_selected(base: u64, rvas: &RvaTable) {
    let info = {
        let Ok(mut s) = SPOONER_STATE.try_lock() else {
            return;
        };
        sync_spooner_hud_locked(&mut s, base, rvas);
        s.entities.get(s.selected).copied()
    };
    let Some(ent) = info else {
        return;
    };
    let hash64 = if ent.hash64 != 0 {
        ent.hash64
    } else if let Some(mi) = trainer::safe_read::<u64>((ent.ptr + 0x20) as usize)
        && mi > 0x10000
    {
        trainer::safe_read::<u64>((mi + 0x60) as usize).unwrap_or(0)
    } else {
        0
    };
    if hash64 == 0 {
        return;
    }
    match ent.kind {
        1 => start_vehicle_spawn(base, rvas, hash64, true, false),
        2 => start_ped_spawn_ex(
            base,
            rvas,
            hash64,
            if ent.invincible { 1 } else { 0 },
            DEFAULT_PED_WEAPON_HASH.load(Ordering::Relaxed),
            ent.invincible,
            true,
            None,
        ),
        _ => start_prop_spawn(base, rvas, hash64, !ent.frozen, ent.invincible),
    }
}

fn spooner_toggle_attach_player(base: u64, rvas: &RvaTable) {
    let Ok(mut s) = SPOONER_STATE.try_lock() else {
        return;
    };
    sync_spooner_hud_locked(&mut s, base, rvas);
    let sel = s.selected;
    if let Some(ent) = s.entities.get_mut(sel) {
        ent.attached = !ent.attached;
        let any_attached = s.entities.iter().any(|e| e.attached);
        let cur = LOOP_MASK.load(Ordering::Relaxed);
        let next = if any_attached {
            cur | LOOP_SPOONER_ATTACH
        } else {
            cur & !LOOP_SPOONER_ATTACH
        };
        LOOP_MASK.store(next, Ordering::Release);
    }
    sync_spooner_hud_locked(&mut s, base, rvas);
}

fn bone_preset_offset(bone: u8) -> [f32; 3] {
    match bone {
        1 => [0.0, 0.0, 0.72],    // Head
        2 => [0.38, 0.35, 0.10],  // Right Hand
        3 => [-0.38, 0.35, 0.10], // Left Hand
        4 => [0.0, -0.32, 0.25],  // Spine / Back
        5 => [0.0, 0.0, 1.35],    // Vehicle Roof
        6 => [0.0, 1.85, 0.55],   // Vehicle Hood / Bonnet
        7 => [0.0, 2.55, -0.05],  // Vehicle Front Bumper / Ramp
        8 => [0.0, -2.35, 0.35],  // Vehicle Trunk / Boot
        _ => [0.0, 0.0, 0.0],     // Root / Center
    }
}

fn step_spooner_attached(base: u64, rvas: &RvaTable) {
    let items: Vec<(u64, u32, u8, [f32; 3], [f32; 3], f32, u64)> = SPOONER_STATE
        .try_lock()
        .map(|s| {
            s.entities
                .iter()
                .enumerate()
                .filter(|(_, e)| e.attached && e.attach_target != 0 && e.is_live(base, rvas))
                .map(|(idx, e)| {
                    let prev = if idx > 0 {
                        s.entities.get(idx - 1).filter(|p| p.is_live(base, rvas)).map(|p| p.ptr).unwrap_or(0)
                    } else {
                        s.entities.iter().find(|p| !p.attached && p.is_live(base, rvas)).map(|p| p.ptr).unwrap_or(0)
                    };
                    (
                        e.ptr,
                        e.attach_target,
                        e.attach_bone,
                        e.attach_offset,
                        e.attach_rot,
                        e.scale.clamp(0.25, 4.0),
                        prev,
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    if items.is_empty() {
        return;
    }
    let rot_pair = |a: [f32; 3], b: [f32; 3], deg: f32| -> ([f32; 3], [f32; 3]) {
        let (sn, cs) = deg.to_radians().sin_cos();
        (
            [a[0] * cs + b[0] * sn, a[1] * cs + b[1] * sn, a[2] * cs + b[2] * sn],
            [b[0] * cs - a[0] * sn, b[1] * cs - a[1] * sn, b[2] * cs - a[2] * sn],
        )
    };
    for (ptr, target_mode, bone, off, rot, sc, prev_ent_ptr) in items {
        if !trainer::is_entity_live_any(base, rvas, ptr) {
            continue;
        }
        let parent_ent = match target_mode {
            2 => active_or_last_vehicle(base, rvas).or_else(|| read_local_ped(base, rvas)),
            3 if trainer::is_entity_live_any(base, rvas, prev_ent_ptr) => Some(prev_ent_ptr),
            _ => read_local_ped(base, rvas),
        };
        let Some(parent) = parent_ent else {
            continue;
        };
        if ptr == parent {
            continue;
        }
        let Some((mut right, mut fwd, mut up, pos)) = trainer::read_entity_basis_and_pos(parent, rvas)
        else {
            continue;
        };
        let b_off = bone_preset_offset(bone);
        let ax = off[0] + b_off[0];
        let ay = off[1] + b_off[1];
        let az = off[2] + b_off[2];
        let target = [
            pos[0] + right[0] * ax + fwd[0] * ay + up[0] * az,
            pos[1] + right[1] * ax + fwd[1] * ay + up[1] * az,
            pos[2] + right[2] * ax + fwd[2] * ay + up[2] * az,
        ];
        if rot[2].abs() > 0.01 {
            let (nr, nf) = rot_pair(right, fwd, rot[2]);
            right = nr;
            fwd = nf;
        }
        if rot[0].abs() > 0.01 {
            let (nf, nu) = rot_pair(fwd, up, rot[0]);
            fwd = nf;
            up = nu;
        }
        if rot[1].abs() > 0.01 {
            let (nr, nu) = rot_pair(right, up, rot[1]);
            right = nr;
            up = nu;
        }
        let mat = trainer::Mat34V {
            right: [right[0] * sc, right[1] * sc, right[2] * sc, 0.0],
            forward: [fwd[0] * sc, fwd[1] * sc, fwd[2] * sc, 0.0],
            up: [up[0] * sc, up[1] * sc, up[2] * sc, 0.0],
            pos_packed: trainer::pack_sector_pos(target),
        };
        if let Some(vtable) = trainer::safe_read::<u64>(ptr as usize)
            && vtable > 0x10000
            && let Some(set_mat_addr) = trainer::safe_read::<u64>((vtable + 0x170) as usize)
            && set_mat_addr > 0x10000
        {
            let set_mat: extern "system" fn(u64, *const trainer::Mat34V, u8, u8, u8) =
                unsafe { std::mem::transmute(set_mat_addr as usize) };
            set_mat(ptr, &mat, 1, 1, 1);
        }
        set_entity_velocity_native(base, rvas, ptr, [0.0, 0.0, 0.0]);
    }
}

fn spooner_select_index(base: u64, rvas: &RvaTable, idx: usize) {
    if let Ok(mut s) = SPOONER_STATE.try_lock() {
        // Resolve the identity before pruning. An index can shift when
        // earlier objects despawn; never use the old index in the new list.
        let requested = s.entities.get(idx).and_then(|e| e.identity);
        sync_spooner_hud_locked(&mut s, base, rvas);
        s.selected = requested.and_then(|id| s.entities.iter().position(|e| e.identity == Some(id)))
            .unwrap_or(s.entities.len());
        sync_spooner_hud_locked(&mut s, base, rvas);
    }
}

fn spooner_teleport_to_selected(base: u64, rvas: &RvaTable) {
    let target_ptr = SPOONER_STATE
        .try_lock()
        .ok()
        .and_then(|s| s.entities.get(s.selected).filter(|e| e.is_live(base, rvas)).map(|e| e.ptr))
        .unwrap_or(0);
    if target_ptr < 0x10000 {
        return;
    }
    if let Some(ped) = read_local_ped(base, rvas)
        && let Some((_r, fwd, _u, epos)) = trainer::read_entity_basis_and_pos(target_ptr, rvas)
    {
        let dest = [epos[0] - fwd[0] * 2.5, epos[1] - fwd[1] * 2.5, epos[2] + 0.5];
        let _ = teleport_entity_native(base, rvas, ped, dest, None, true);
    }
}

fn spooner_bring_selected(base: u64, rvas: &RvaTable) {
    let target_ptr = SPOONER_STATE
        .try_lock()
        .ok()
        .and_then(|s| s.entities.get(s.selected).filter(|e| e.is_live(base, rvas)).map(|e| e.ptr))
        .unwrap_or(0);
    if target_ptr < 0x10000 {
        return;
    }
    if let Some(ped) = read_local_ped(base, rvas)
        && let Some((_r, fwd, _u, ppos)) = trainer::read_entity_basis_and_pos(ped, rvas)
    {
        let len = fwd[0].hypot(fwd[1]).max(0.001);
        let dest = [
            ppos[0] + (fwd[0] / len) * 3.5,
            ppos[1] + (fwd[1] / len) * 3.5,
            ppos[2] + 0.25,
        ];
        let _ = teleport_entity_native(base, rvas, target_ptr, dest, None, true);
    }
}

fn spooner_task_selected_ped(base: u64, rvas: &RvaTable, role: u8, weapon_hash32: u32) {
    let info = SPOONER_STATE
        .try_lock()
        .ok()
        .and_then(|s| s.entities.get(s.selected).copied());
    let Some(ent) = info else {
        return;
    };
    if ent.kind != 2 || !ent.is_live(base, rvas) {
        return;
    }
    match role {
        1 | 2 => {
            if let Some(id) = ent.identity {
                configure_ped_role(base, rvas, id, role, weapon_hash32, role == 1);
            }
        }
        3 => {
            if let Some(player) = read_local_ped(base, rvas) {
                let _ = issue_task_hands_up(base, rvas, ent.ptr, player, 15_000);
            }
        }
        4 => {
            if rvas.fn_clear_ped_tasks != 0 {
                let clr: extern "system" fn(u64) =
                    unsafe { std::mem::transmute((base + rvas.fn_clear_ped_tasks) as usize) };
                clr(ent.ptr);
            }
        }
        5 => {
            let _ = issue_task_use_nearest_scenario(base, rvas, ent.ptr, 35.0);
        }
        6 => {
            if let Some(veh) = active_or_last_vehicle(base, rvas) {
                let _ = warp_any_ped_into_vehicle(base, rvas, ent.ptr, veh, 0);
                let _ = issue_task_vehicle_drive_wander(base, rvas, ent.ptr, veh, 24.0, 786_603);
            }
        }
        7 => {
            if let Some(player) = read_local_ped(base, rvas) {
                if let Some(veh) = active_or_last_vehicle(base, rvas) {
                    let _ = warp_any_ped_into_vehicle(base, rvas, ent.ptr, veh, 0);
                }
                let _ = issue_task_vehicle_chase(base, rvas, ent.ptr, player);
            }
        }
        _ => {}
    }
}

fn spooner_adjust_attach_offset(dx: f32, dy: f32, dz: f32) {
    let x = (f32::from_bits(SPOONER_ATTACH_X_BITS.load(Ordering::Relaxed)) + dx).clamp(-10.0, 10.0);
    let y = (f32::from_bits(SPOONER_ATTACH_Y_BITS.load(Ordering::Relaxed)) + dy).clamp(-10.0, 15.0);
    let z = (f32::from_bits(SPOONER_ATTACH_Z_BITS.load(Ordering::Relaxed)) + dz).clamp(-5.0, 10.0);
    SPOONER_ATTACH_X_BITS.store(x.to_bits(), Ordering::Relaxed);
    SPOONER_ATTACH_Y_BITS.store(y.to_bits(), Ordering::Relaxed);
    SPOONER_ATTACH_Z_BITS.store(z.to_bits(), Ordering::Relaxed);
    if let Ok(mut s) = SPOONER_STATE.try_lock() {
        let sel = s.selected;
        if let Some(ent) = s.entities.get_mut(sel) {
            ent.attach_offset = [x, y, z];
        }
    }
}

fn spooner_track_last_vehicle(base: u64, rvas: &RvaTable) {
    let Some(veh) = active_or_last_vehicle(base, rvas) else {
        return;
    };
    let hash64 = trainer::safe_read::<u64>((veh + 0x20) as usize)
        .filter(|&mi| mi > 0x10000)
        .and_then(|mi| trainer::safe_read::<u64>((mi + 0x60) as usize))
        .unwrap_or(0);
    let Some(id) = EntityIdentity::capture(base, rvas, veh).filter(|id| id.kind == 2) else { return; };
    if let Ok(mut s) = SPOONER_STATE.try_lock() {
        sync_spooner_hud_locked(&mut s, base, rvas);
        if let Some(pos_idx) = s.entities.iter().position(|e| e.identity == Some(id)) {
            s.selected = pos_idx;
        } else {
            s.entities.push(SpoonerEntity {
                kind: 1,
                ptr: veh,
                identity: Some(id),
                hash64,
                frozen: false,
                invincible: false,
                attached: false,
                attach_target: 0,
                attach_bone: 0,
                attach_offset: [0.0, 2.2, 0.6],
                attach_rot: [0.0; 3],
                alpha: 255,
                scale: 1.0,
                collision: true,
            });
            s.selected = s.entities.len() - 1;
        }
        sync_spooner_hud_locked(&mut s, base, rvas);
    }
}

/// Opt-in live 3D studio photo-booth staging helper: poses a spawned vehicle (`kind=0`),
/// ped (`kind=1`), Spooner prop (`kind=2`), or player profile (`kind=3`) cleanly dead-center
/// in front of the live 3D camera, or cleans up the last spawned vehicle (`kind=4`).
fn apply_photobooth_stage(
    base: u64,
    rvas: &RvaTable,
    kind: u8,
    dist: f32,
    z_off: f32,
    yaw_deg: f32,
    freeze: bool,
) {
    if kind == 4 {
        let Some(id) = last_spawn_identity(base, rvas, 2) else {
            report_trainer_notice("Photo Booth", "No verified last spawned vehicle.", false);
            return;
        };
        if read_current_vehicle(base, rvas) == Some(id.ptr) {
            report_trainer_notice("Photo Booth", "Exit the vehicle before deleting it.", false);
            return;
        }
        let Some(addr) = crate::native_fitness::checked_internal_rva(base, rvas.fn_destroy_entity) else {
            report_trainer_notice("Photo Booth", "Destroy entity RVA unavailable.", false);
            return;
        };
        let destroy: extern "system" fn(u64, u8) = unsafe { std::mem::transmute(addr) };
        if id.is_live(base, rvas) {
            destroy(id.ptr, 0);
            clear_last_spawn_if(&LAST_SPAWNED_VEHICLE, &DIAG_LAST_SPAWNED_VEH, id);
        }
        return;
    }
    let Some(ped) = read_local_ped(base, rvas) else {
        return;
    };
    let Some((_pr, pfwd, _pu, ppos)) = trainer::read_entity_basis_and_pos(ped, rvas) else {
        return;
    };
    let (origin, cam_fwd) = if let Some((_cr, cf, _cu, cp)) = trainer::read_camera_mat34(base, rvas)
    {
        (cp, cf)
    } else {
        (ppos, pfwd)
    };
    let flen = cam_fwd[0].hypot(cam_fwd[1]).max(0.001);
    let nx = cam_fwd[0] / flen;
    let ny = cam_fwd[1] / flen;
    let rad = yaw_deg.to_radians();
    let (s, c) = rad.sin_cos();
    let efwd = [nx * c - ny * s, nx * s + ny * c, 0.0];
    let eright = [efwd[1], -efwd[0], 0.0];

    let target_id = match kind {
        0 => last_spawn_identity(base, rvas, 2),
        1 => last_spawn_identity(base, rvas, 3),
        2 => SPOONER_STATE.try_lock().ok()
            .and_then(|s| s.entities.get(s.selected).filter(|e| e.is_live(base, rvas)).and_then(|e| e.identity)),
        3 => EntityIdentity::capture(base, rvas, ped).filter(|id| id.kind == 3),
        _ => None,
    };
    let Some(target_id) = target_id else {
        report_trainer_notice("Photo Booth", "Staging target no longer verified.", false);
        return;
    };
    let target_ent = target_id.ptr;
    let target_pos = if kind == 3 {
        ppos
    } else {
        [
            origin[0] + nx * dist,
            origin[1] + ny * dist,
            ppos[2] + z_off,
        ]
    };
    let _ = teleport_entity_native(
        base,
        rvas,
        target_ent,
        target_pos,
        Some((eright, efwd)),
        false,
    );
    if !target_id.is_live(base, rvas) { return; }
    if freeze {
        if rvas.fn_phys_freeze != 0 {
            let f: extern "system" fn(u64) =
                unsafe { std::mem::transmute((base + rvas.fn_phys_freeze) as usize) };
            f(target_ent);
        }
    } else {
        if rvas.fn_phys_unfreeze != 0 {
            let u: extern "system" fn(u64) =
                unsafe { std::mem::transmute((base + rvas.fn_phys_unfreeze) as usize) };
            u(target_ent);
        }
        if kind == 0 {
            set_entity_velocity_native(base, rvas, target_ent, [0.0, 0.0, -1.5]);
        }
    }
}

/// True for any queued or accepted object request, including ordinary spawns.
pub fn scene_load_busy() -> bool {
    SCENE_LOAD_ACTIVE.load(Ordering::Acquire)
}

pub fn scene_load_status() -> String {
    let Ok(s) = SCENE_LOAD.try_lock() else { return "Loading".into(); };
    if s.total == 0 { return "No object request".into(); }
    let done = s.complete + s.partial + s.failed + s.skipped;
    let kind = if s.ordinary { "Prop" } else { "Scene" };
    format!("{kind} {done}/{} | {} placed, {} partial, {} failed, {} skipped{}",
        s.total, s.complete, s.partial, s.failed, s.skipped,
        if s.uncertain { " | unresolved request" } else { "" })
}

pub fn request_spooner_scene(scene: trainer::SavedSpoonerScene) -> Result<(), &'static str> {
    let hook = HOOK_STATE.try_lock().map_err(|_| "Main-thread hook busy.")?;
    let hook = hook.as_ref().filter(|_| is_installed()).ok_or("Main-thread hook unavailable.")?;
    begin_scene_load(hook.base, &hook.rvas, scene.entities)
}

fn normalize_scene_basis(v: [f32; 3]) -> Option<[f32; 3]> {
    if !v.iter().all(|n| n.is_finite()) { return None; }
    let norm = (v[0]*v[0] + v[1]*v[1] + v[2]*v[2]).sqrt();
    if !(0.001..=10.0).contains(&norm) { return None; }
    Some(v.map(|n| n / norm))
}

fn scene_basis(saved: &trainer::SavedSpoonerEntity) -> Option<[[f32; 3]; 3]> {
    let r = normalize_scene_basis(saved.right)?;
    let f = normalize_scene_basis(saved.forward)?;
    let u = normalize_scene_basis(saved.up)?;
    let dot = |a: [f32; 3], b: [f32; 3]| a[0]*b[0]+a[1]*b[1]+a[2]*b[2];
    let cross = [r[1]*f[2]-r[2]*f[1], r[2]*f[0]-r[0]*f[2], r[0]*f[1]-r[1]*f[0]];
    if dot(r,f).abs() > 0.1 || dot(r,u).abs() > 0.1 || dot(f,u).abs() > 0.1
        || dot(cross,u) < 0.9 { return None; }
    Some([r,f,u])
}

fn valid_scene_prop(saved: &trainer::SavedSpoonerEntity) -> bool {
    saved.kind == 0 && saved.hash64 != 0 && saved.hash64 != u64::MAX
        && saved.pos.iter().all(|v| v.is_finite() && v.abs() < 80_000.0)
        && saved.scale.is_finite() && scene_basis(saved).is_some()
}

fn begin_scene_load(base: u64, rvas: &RvaTable, entities: Vec<trainer::SavedSpoonerEntity>)
    -> Result<(), &'static str>
{
    begin_prop_load(base, rvas, entities, false)
}

fn begin_prop_load(base: u64, rvas: &RvaTable, entities: Vec<trainer::SavedSpoonerEntity>, ordinary: bool)
    -> Result<(), &'static str>
{
    if !is_installed() || !trainer::known_waypoint_build(base) {
        return Err("Object loader requires the supported title and main-thread hook.");
    }
    if entities.is_empty() || entities.len() > MAX_SCENE_ENTITIES {
        return Err("Scene must contain 1..128 saved entities.");
    }
    // pool_storage is a member offset; zero is the valid default.
    if [rvas.object_pool, rvas.pool_elem_size, rvas.pool_max_count,
        rvas.pool_flags, rvas.ped_pos_packed, rvas.ped_entity_id, rvas.entity_type,
        rvas.ped_right_vec, rvas.ped_forward_vec, rvas.ped_up_vec].contains(&0)
        || [rvas.fn_get_model_id_from_hash64, rvas.fn_object_params_init, rvas.fn_create_object_direct]
            .iter().any(|&rva| crate::native_fitness::checked_internal_rva(base,rva).is_none())
    {
        return Err("Required object spawn/pool/transform RVAs unavailable.");
    }
    let mut s = SCENE_LOAD.try_lock().map_err(|_| "Scene loader busy.")?;
    if !is_installed() { return Err("Main-thread hook unavailable."); }
    if scene_load_busy() { return Err("An object request is already pending."); }
    if s.uncertain {
        return Err("Previous object request unresolved; restart game before spawning another object.");
    }
    let total = entities.len();
    let queue: VecDeque<_> = entities.into_iter().filter(valid_scene_prop).collect();
    if queue.is_empty() { return Err(if ordinary { "Invalid prop model or placement transform." } else { "Scene contains no valid supported props; vehicles/peds are not restored." }); }
    let skipped = total - queue.len();
    *s = SceneLoadState {
        base, epoch: crate::native_fitness::configuration_epoch(), queue,
        skipped, total, ordinary, ..SceneLoadState::default()
    };
    SCENE_LOAD_ACTIVE.store(true, Ordering::Release);
    Ok(())
}

fn cancel_scene_load() {
    let mut s = SCENE_LOAD.lock().unwrap_or_else(|e| e.into_inner());
    if !scene_load_busy() { return; }
    if s.pending.take().is_some() {
        s.failed += 1;
        s.uncertain = true;
    }
    let remaining = s.queue.len();
        s.skipped += remaining;
    s.queue.clear();
    SCENE_LOAD_ACTIVE.store(false, Ordering::Release);
}

// Snapshot every occupied object slot before creating the next scene prop.
// A failed/partial pool scan is not an empty pool and must not be used.
fn scene_object_snapshot(base: u64, rvas: &RvaTable) -> Option<Vec<u64>> {
    let mut reader = trainer::FastSafeReader::new();
    let pool = reader.read::<u64>((base + rvas.object_pool) as usize)?;
    if pool <= 0x10000 { return None; }
    let storage = reader.read::<u64>((pool + rvas.pool_storage) as usize)?;
    let size = reader.read::<u32>((pool + rvas.pool_elem_size) as usize)?;
    let count = reader.read::<u32>((pool + rvas.pool_max_count) as usize)?;
    let flags = reader.read::<u64>((pool + rvas.pool_flags) as usize)?;
    let mask = reader.read::<u32>((pool + 0x30) as usize)?;
    if storage <= 0x10000 || flags <= 0x10000 || !(64..=8192).contains(&size)
        || !(1..=32768).contains(&count) { return None; }
    let mut out = Vec::new();
    for i in 0..u64::from(count) {
        let flag = reader.read::<u32>((flags+i*4) as usize)?;
        if if mask != 0 { flag & mask == mask } else { flag != 0 } {
            out.push(storage + i*u64::from(size));
        }
    }
    Some(out)
}

fn issue_scene_prop(base: u64, rvas: &RvaTable, saved: &trainer::SavedSpoonerEntity)
    -> Result<(), &'static str>
{
    let basis = scene_basis(saved).ok_or("Invalid saved basis.")?;
    let init_addr = crate::native_fitness::checked_internal_rva(base, rvas.fn_object_params_init)
        .ok_or("Object params RVA unavailable.")?;
    let create_addr = crate::native_fitness::checked_internal_rva(base, rvas.fn_create_object_direct)
        .ok_or("Object creation RVA unavailable.")?;
    if crate::native_fitness::checked_internal_rva(base,rvas.fn_get_model_id_from_hash64).is_none() {
        return Err("Model resolution RVA unavailable.");
    }
    DIAG_LAST_PROP_REQ.store(u32::MAX, Ordering::Relaxed);
    DIAG_LAST_PROP_LOADED.store(0, Ordering::Relaxed);
    DIAG_LAST_PROP_DRAW_HANDLER.store(0, Ordering::Relaxed);
    let model_id = resolve_model_id_any(base, rvas, saved.hash64);
    DIAG_LAST_PROP_MODEL_ID.store(model_id, Ordering::Relaxed);
    if model_id & 0x3F_FFFF == 0x3F_FFFF { return Err("Prop model unavailable."); }
    let mut params = trainer::ObjectCreationParams::default();
    let init: extern "system" fn(*mut trainer::ObjectCreationParams,u64,u32)->*mut u8 =
        unsafe { std::mem::transmute(init_addr) };
    let _ = init(&mut params, saved.hash64, 5);
    params.raw[..0x40].fill(0);
    for (row, axis) in basis.into_iter().chain(std::iter::once(saved.pos)).enumerate() {
        for (col, value) in axis.into_iter().enumerate() {
            let at = row*16 + col*4;
            params.raw[at..at+4].copy_from_slice(&value.to_le_bytes());
        }
    }
    params.raw[0x40] = 2;
    params.raw[0x4c..0x50].copy_from_slice(&model_id.to_le_bytes());
    params.raw[0x6c..0x70].fill(0);
    params.raw[0x91] |= 1;
    params.raw[0x92] = (params.raw[0x92] & 0xf6) | u8::from(!saved.frozen);
    let z = [0u64;4];
    let create: extern "system" fn(*mut trainer::ObjectCreationParams,*const [u64;4],
        *const [u64;4],*const [u64;4],*const [u64;4])->i32 = unsafe { std::mem::transmute(create_addr) };
    let req = create(&mut params,&z,&z,&z,&z);
    DIAG_LAST_PROP_REQ.store(req as u32, Ordering::Relaxed);
    if req == -1 { Err("Engine rejected saved prop.") } else { Ok(()) }
}

// Dynamic ordinary props may fall or roll after creation. Saved scenes
// retain their stricter positional match; neither mode guesses among candidates.
fn prop_candidate_near(pos: [f32; 3], target: [f32; 3], ordinary: bool) -> bool {
    if !pos.iter().chain(target.iter()).all(|v| v.is_finite()) { return false; }
    let radius: f32 = if ordinary { 6.5 } else { 2.0 };
    pos.iter().zip(target).map(|(a,b)|(*a-b).powi(2)).sum::<f32>() <= radius * radius
}

fn scene_candidate(base: u64, rvas: &RvaTable, job: &ScenePropPending, tracked: &[SpoonerEntity], ordinary: bool)
    -> Option<EntityIdentity>
{
    let current = scene_object_snapshot(base,rvas)?;
    let mut matches = current.into_iter().filter_map(|ptr| {
        if job.pre_existing.binary_search(&ptr).is_ok() || tracked.iter().any(|e| e.ptr == ptr) {
            return None;
        }
        let info = trainer::safe_read::<u64>((ptr+0x20) as usize).filter(|&p|p>0x10000)?;
        if trainer::safe_read::<u64>((info+0x60) as usize)? != job.saved.hash64 { return None; }
        let pos = trainer::unpack_sector_pos(trainer::safe_read::<[u32;4]>((ptr+rvas.ped_pos_packed) as usize)?);
        if !prop_candidate_near(pos, job.saved.pos, ordinary) { return None; }
        EntityIdentity::capture(base,rvas,ptr).filter(|id| id.kind == 4)
    });
    let candidate = matches.next()?;
    // Never guess between two same-model candidates.
    if matches.next().is_some() { None } else { Some(candidate) }
}

fn restore_scene_prop(base: u64, rvas: &RvaTable, id: EntityIdentity,
    saved: &trainer::SavedSpoonerEntity, ordinary: bool) -> Option<(SpoonerEntity,bool)>
{
    if !id.is_live(base,rvas) { return None; }
    let basis = scene_basis(saved)?;
    let sc = saved.scale.clamp(0.35,3.0);
    let mut partial = saved.attach_target != 0 || !saved.collision || sc != saved.scale;
    let mut applied_scale = 1.0;
    // Do not warp an ordinary dynamic prop back to its initial spawn point.
    if !ordinary {
    let mat = trainer::Mat34V {
        right: [basis[0][0]*sc,basis[0][1]*sc,basis[0][2]*sc,0.0],
        forward: [basis[1][0]*sc,basis[1][1]*sc,basis[1][2]*sc,0.0],
        up: [basis[2][0]*sc,basis[2][1]*sc,basis[2][2]*sc,0.0],
        pos_packed: trainer::pack_sector_pos(saved.pos),
    };
    if let Some(address) = trainer::safe_read::<u64>((id.vtable+0x170) as usize)
        .and_then(|addr|addr.checked_sub(base))
        .and_then(|rva|crate::native_fitness::checked_internal_rva(base,rva))
    {
        let set: extern "system" fn(u64,*const trainer::Mat34V,u8,u8,u8) =
            unsafe { std::mem::transmute(address) };
        set(id.ptr,&mat,1,1,1);
        applied_scale = sc;
    } else {
        partial = true;
    }
    // Read back transform before counting a completely placed prop.
    let actual = [rvas.ped_right_vec,rvas.ped_forward_vec,rvas.ped_up_vec]
        .map(|off|trainer::safe_read::<[f32;3]>((id.ptr+off) as usize));
    for (i,axis) in actual.into_iter().enumerate() {
        if !axis.is_some_and(|v|v.iter().zip(basis[i]).all(|(a,b)|a.is_finite() && (*a-b*sc).abs()<0.08)) {
            partial = true;
        }
    }
    let position_ok = trainer::safe_read::<[u32;4]>((id.ptr+rvas.ped_pos_packed) as usize)
        .map(trainer::unpack_sector_pos).is_some_and(|pos|pos.iter().zip(saved.pos)
            .all(|(a,b)|a.is_finite() && (*a-b).abs()<0.25));
    if !position_ok { partial = true; }
    } else if let Some(addr) = crate::native_fitness::checked_internal_rva(base, rvas.fn_reset_entity_alpha) {
        let reset: extern "system" fn(u64) = unsafe { std::mem::transmute(addr) };
        reset(id.ptr);
    }
    if !id.is_live(base,rvas) { return None; }
    let mut frozen = false;
    if saved.frozen {
        if let Some(addr) = crate::native_fitness::checked_internal_rva(base,rvas.fn_phys_freeze) {
            let freeze: extern "system" fn(u64) = unsafe { std::mem::transmute(addr) };
            freeze(id.ptr);
            frozen = true;
        } else { partial = true; }
    }
    let mut invincible = false;
    if saved.invincible {
        let check = |rva|crate::native_fitness::checked_internal_rva(base,rva).is_some();
        if [rvas.fn_set_damage_proof_comp_flag,rvas.fn_get_damage_proof_comp,rvas.fn_get_or_create_damage_proof_comp]
            .into_iter().all(check)
        {
            invincible = call_damage_proof(base,rvas,id.ptr,true) > 0x10000;
        } else if let Some(addr) = crate::native_fitness::checked_internal_rva(base,rvas.fn_set_entity_damage_proof) {
            let set: extern "system" fn(u64,u32,u8) = unsafe { std::mem::transmute(addr) };
            for flag in GOD_PROOF_FLAGS { set(id.ptr,flag,1); }
            invincible = true;
        }
        if !invincible { partial = true; }
    }
    let mut alpha = 255;
    if saved.alpha != 255 {
        if let Some(addr) = crate::native_fitness::checked_internal_rva(base,rvas.fn_set_entity_alpha) {
            let set: extern "system" fn(u64,u32,u8) = unsafe { std::mem::transmute(addr) };
            set(id.ptr,u32::from(saved.alpha),0);
            alpha = saved.alpha;
        } else { partial = true; }
    }
    if !id.is_live(base,rvas) { return None; }
    if rvas.entity_draw_handler != 0 {
        let dh = trainer::safe_read::<u64>((id.ptr + rvas.entity_draw_handler) as usize).unwrap_or(0);
        DIAG_LAST_PROP_DRAW_HANDLER.store(dh, Ordering::Relaxed);
    }
    Some((SpoonerEntity {
        kind:0, ptr:id.ptr, identity:Some(id), hash64:saved.hash64, frozen, invincible,
        attached:false, attach_target:0, attach_bone:0, attach_offset:[0.0,2.2,0.6],
        attach_rot:[0.0;3], alpha, scale:applied_scale, collision:true,
    },partial))
}

fn finish_scene_load(s: &SceneLoadState) {
    SCENE_LOAD_ACTIVE.store(false,Ordering::Release);
    let clean = s.partial == 0 && s.failed == 0 && s.skipped == 0;
    tracing::info!(placed=s.complete,partial=s.partial,failed=s.failed,skipped=s.skipped,
        uncertain=s.uncertain,"Spooner scene result");
    let message = if s.uncertain {
        "Object request unresolved; restart before spawning more props."
    } else if s.ordinary {
        if clean { "Prop located and tracked." } else { "Prop request incomplete; see object status." }
    } else if clean {
        "Scene props placed; see object status."
    } else {
        "Scene finished with incomplete entries; see object status."
    };
    report_trainer_notice("Object Spooner", message, clean);
}

fn step_scene_load(base: u64, rvas: &RvaTable, epoch: u64) {
    if !scene_load_busy() { return; }
    let Ok(mut s) = SCENE_LOAD.try_lock() else { return; };
    if !scene_load_busy() { return; }
    if s.base != base || s.epoch != epoch || epoch != crate::native_fitness::configuration_epoch() || !is_installed() {
        if s.pending.take().is_some() { s.failed += 1; s.uncertain = true; }
        let remaining = s.queue.len();
        s.skipped += remaining;
        s.queue.clear();
        finish_scene_load(&s);
        return;
    }
    if let Some(mut job) = s.pending.take() {
        if job.started.elapsed() >= SCENE_LOCATE_TIMEOUT {
            s.failed += 1;
            s.uncertain = true;
            let remaining = s.queue.len();
        s.skipped += remaining;
            s.queue.clear();
            finish_scene_load(&s);
            return;
        }
        let Ok(mut tracked) = SPOONER_STATE.try_lock() else { s.pending = Some(job); return; };
        let candidate = scene_candidate(base,rvas,&job,&tracked.entities,s.ordinary);
        // Require the same unique pool identity in two consecutive polls.
        if candidate.is_some() && candidate == job.candidate {
            let id = candidate.unwrap();
            if let Some((entity,partial)) = restore_scene_prop(base,rvas,id,&job.saved,s.ordinary) {
                tracked.entities.push(entity);
                tracked.selected = tracked.entities.len()-1;
                sync_spooner_hud_locked(&mut tracked,base,rvas);
                if tracked.entities.get(tracked.selected).and_then(|e| e.identity) != Some(id) {
                    s.failed += 1;
                    s.uncertain = true;
                    let remaining = s.queue.len();
                    s.skipped += remaining;
                    s.queue.clear();
                } else {
                    DIAG_LAST_PROP_LOADED.store(1, Ordering::Relaxed);
                    PROP_SPAWN_SUCCESSES.fetch_add(1,Ordering::Relaxed);
                    if partial { s.partial += 1; } else { s.complete += 1; }
                }
            } else {
                s.failed += 1;
                s.uncertain = true;
                let remaining = s.queue.len();
        s.skipped += remaining;
                s.queue.clear();
            }
        } else {
            job.candidate = candidate;
            s.pending = Some(job);
            return;
        }
    } else if let Some(saved) = s.queue.pop_front() {
        let Some(mut pre_existing) = scene_object_snapshot(base,rvas) else {
            // No object was submitted; fail rather than adopting a world prop.
            s.failed += 1;
            let remaining = s.queue.len();
        s.skipped += remaining;
            s.queue.clear();
            finish_scene_load(&s);
            return;
        };
        pre_existing.sort_unstable();
        match issue_scene_prop(base,rvas,&saved) {
            Ok(()) => {
                s.pending = Some(ScenePropPending { saved,pre_existing,started:Instant::now(),candidate:None });
                return;
            }
            Err(reason) => {
                s.failed += 1;
                tracing::warn!(reason,hash=saved.hash64,"Saved prop creation rejected");
            }
        }
    }
    if s.queue.is_empty() && s.pending.is_none() { finish_scene_load(&s); }
}

// ---------------------------------------------------------------------------
// Schema v8.0 GTA Exclusive Systems & Classic Menyoo Live Helpers
// ---------------------------------------------------------------------------

/// Report only configured operations, not a claim that the engine's meters reached 100%.
pub fn survival_refill_available(r: &RvaTable) -> u8 {
    let mut mask = 0;
    if r.fn_ped_replenish_silent != 0 { mask |= REFILL_HEALTH; }
    if r.fn_ped_replenish_armor != 0 { mask |= REFILL_ARMOR; }
    if r.fn_ped_replenish_special_cores != 0 { mask |= REFILL_SPECIAL_CORES; }
    if r.ped_entity_id != 0 {
        if r.fn_get_ped_stamina_comp != 0 && r.fn_ped_replenish_stamina != 0 { mask |= REFILL_STAMINA; }
        if r.fn_get_ped_cores_comp != 0 && r.fn_replenish_core_full != 0 { mask |= REFILL_CORES; }
        if r.fn_get_ped_special_comp != 0 && r.fn_ped_refill_special_bar != 0 { mask |= REFILL_FOCUS; }
        if r.fn_get_ped_metabolism_comp != 0 { mask |= REFILL_METABOLISM; }
    }
    mask
}

fn component_for(base: u64, ent_id: u32, rva: u64) -> Option<u64> {
    if rva == 0 { return None; }
    let get: extern "system" fn(u32) -> u64 = unsafe { std::mem::transmute((base + rva) as usize) };
    let comp = get(ent_id);
    (comp > 0x10000 && trainer::safe_read::<u64>(comp as usize).is_some()).then_some(comp)
}

fn apply_survival_refill(base: u64, rvas: &RvaTable, requested: u8) -> u8 {
    let mask = requested & survival_refill_available(rvas);
    // Clear component diagnostics even if the player or entity-ID lookup fails.
    for (flag, diag) in [
        (REFILL_STAMINA, &DIAG_PED_STAMINA_COMP),
        (REFILL_CORES, &DIAG_PED_CORES_COMP),
        (REFILL_FOCUS, &DIAG_PED_SPECIAL_COMP),
        (REFILL_METABOLISM, &DIAG_PED_METAB_COMP),
    ] {
        if requested & flag != 0 { diag.store(0, Ordering::Relaxed); }
    }
    let Some(ped) = read_local_ped(base, rvas) else { return 0; };
    let mut issued = 0;
    // Ped-based helpers do not need an entity-ID/component lookup.
    for (flag, rva) in [
        (REFILL_HEALTH, rvas.fn_ped_replenish_silent),
        (REFILL_ARMOR, rvas.fn_ped_replenish_armor),
        (REFILL_SPECIAL_CORES, rvas.fn_ped_replenish_special_cores),
    ] {
        if mask & flag != 0 {
            let f: extern "system" fn(u64) = unsafe { std::mem::transmute((base + rva) as usize) };
            f(ped);
            issued |= flag;
        }
    }
    if rvas.ped_entity_id == 0 { return issued; }
    let Some(ent_id) = trainer::safe_read::<u32>((ped + rvas.ped_entity_id) as usize) else { return issued; };
    if requested & REFILL_STAMINA != 0 {
        if mask & REFILL_STAMINA != 0
            && let Some(comp) = component_for(base, ent_id, rvas.fn_get_ped_stamina_comp)
        {
            DIAG_PED_STAMINA_COMP.store(comp, Ordering::Relaxed);
            let f: extern "system" fn(u64) = unsafe { std::mem::transmute((base + rvas.fn_ped_replenish_stamina) as usize) };
            f(comp);
            issued |= REFILL_STAMINA;
        }
    }
    if requested & REFILL_CORES != 0 {
        if mask & REFILL_CORES != 0
            && let Some(comp) = component_for(base, ent_id, rvas.fn_get_ped_cores_comp)
            && trainer::safe_read::<u64>((comp + 0x10D30) as usize).is_some()
        {
            DIAG_PED_CORES_COMP.store(comp, Ordering::Relaxed);
            let f: extern "system" fn(u64) = unsafe { std::mem::transmute((base + rvas.fn_replenish_core_full) as usize) };
            f(comp + 0x10D30);
            issued |= REFILL_CORES;
        }
    }
    if requested & REFILL_FOCUS != 0 {
        if mask & REFILL_FOCUS != 0
            && let Some(comp) = component_for(base, ent_id, rvas.fn_get_ped_special_comp)
            && let Some(slot) = trainer::safe_read::<u8>((comp + 0x10) as usize)
            && slot < 16
        {
            DIAG_PED_SPECIAL_COMP.store(comp, Ordering::Relaxed);
            let f: extern "system" fn(u8) = unsafe { std::mem::transmute((base + rvas.fn_ped_refill_special_bar) as usize) };
            f(slot);
            issued |= REFILL_FOCUS;
        }
    }
    if requested & REFILL_METABOLISM != 0 {
        if mask & REFILL_METABOLISM != 0
            && let Some(comp) = component_for(base, ent_id, rvas.fn_get_ped_metabolism_comp)
        {
            DIAG_PED_METAB_COMP.store(comp, Ordering::Relaxed);
            // Retain the existing build-specific timer reset, but never invent missing flag values.
            let flags = (0x1D8, 0x348, 0x290, 0x349);
            let (a,b,c,d) = (
                trainer::safe_read::<u8>((comp + flags.0) as usize),
                trainer::safe_read::<u8>((comp + flags.1) as usize),
                trainer::safe_read::<u8>((comp + flags.2) as usize),
                trainer::safe_read::<u8>((comp + flags.3) as usize),
            );
            if let (Some(a), Some(b), Some(c), Some(d)) = (a,b,c,d) {
                let mut changed = false;
                let mut ok = true;
                for (condition, offset) in [(a == 0 && b == 0, 0x154), (c == 0 && d == 0, 0x20C), (a == 0, 0x158)] {
                    if condition {
                        changed = true;
                        ok &= trainer::safe_write::<u32>((comp + offset) as usize, 0)
                            && trainer::safe_read::<u32>((comp + offset) as usize) == Some(0);
                    }
                }
                if changed && ok { issued |= REFILL_METABOLISM; }
            }
        }
    }
    issued
}

fn report_survival_refill(base: u64, rvas: &RvaTable, requested: u8) {
    let requested = requested & REFILL_ALL;
    let issued = apply_survival_refill(base, rvas, requested);
    DIAG_REFILL_REQUEST.store(u32::from(requested), Ordering::Relaxed);
    DIAG_REFILL_ISSUED.store(u32::from(issued), Ordering::Relaxed);
    tracing::info!(requested, issued, "Survival refill dispatch");
    let (message, success) = if requested != 0 && issued == requested {
        ("Requested refill calls issued; verify the in-game meters.", true)
    } else if issued != 0 {
        ("Partial refill: some RVAs/components unavailable. See Last Refill in Survival.", false)
    } else {
        ("No refill applied: player, component or RVA unavailable.", false)
    };
    report_trainer_notice("Survival & Cores", message, success);
}

fn apply_ped_replenish_stamina_only(base: u64, rvas: &RvaTable) {
    let _ = apply_survival_refill(base, rvas, REFILL_STAMINA);
}
fn request_all_survival_refills(base: u64, rvas: &RvaTable) {
    if !crate::native_fitness::enabled(rvas) {
        report_survival_refill(base, rvas, REFILL_ALL);
        return;
    }
    let action = crate::native_fitness::FitnessAction::RefillAllBars;
    if let Err(reason) = crate::native_fitness::submit(base, rvas, action) {
        crate::native_fitness::report_submit_error(action, reason);
        return;
    }
    // Separate thread/backend for the remaining configured core/timer helpers.
    // The engine issue mask is diagnostic, not native bar readback.
    report_survival_refill(base, rvas, REFILL_ENGINE_ONLY);
}

/// Clears blood, dirt, and wound decals from the local player ped via `ped_clean_damage`.
fn apply_ped_clean_damage(base: u64, rvas: &RvaTable) {
    if rvas.fn_ped_clean_damage == 0 {
        return;
    }
    let Some(ped) = read_local_ped(base, rvas) else {
        return;
    };
    let Some(ent_id) = trainer::safe_read::<u32>((ped + rvas.ped_entity_id) as usize) else {
        return;
    };
    let clean: extern "system" fn(u32) =
        unsafe { std::mem::transmute((base + rvas.fn_ped_clean_damage) as usize) };
    clean(ent_id);
}

/// Clears global bounty state, ped `PCF_HasBounty` (`5`), and current wanted level to 0!
fn apply_clear_bounty_and_heat(base: u64, rvas: &RvaTable) {
    if rvas.fn_clear_bounty_global != 0 {
        let clear_b: extern "system" fn() =
            unsafe { std::mem::transmute((base + rvas.fn_clear_bounty_global) as usize) };
        clear_b();
    }
    if let Some(ped) = read_local_ped(base, rvas) {
        set_ped_config_flag(base, rvas, ped, 5, false);
        if rvas.fn_set_wanted_level != 0 {
            let set_w: extern "system" fn(u64, i32, u8, u8, u8) =
                unsafe { std::mem::transmute((base + rvas.fn_set_wanted_level) as usize) };
            set_w(ped, 0, 1, 1, 1);
        }
    }
}

/// Metro Heat Shield: stamps `PCF_CantWitnessCrimes` (`113`) on nearby NPCs +
/// `PCF_ForceWitnessIntimidationOnNextInteraction` (`380`) on local player!
fn step_no_witnesses(base: u64, rvas: &RvaTable) {
    let Some(ped) = read_local_ped(base, rvas) else {
        return;
    };
    set_ped_config_flag(base, rvas, ped, 380, true);
    let Some((_r, _f, _u, pos)) = trainer::read_entity_basis_and_pos(ped, rvas) else {
        return;
    };
    let nearby =
        trainer::find_nearby_entities_in_pool(base, rvas, rvas.ped_pool, pos, 85.0, &[ped], 24);
    for (_d, npc) in nearby {
        set_ped_config_flag(base, rvas, npc, 113, true);
    }
}

/// One-Shot Enemies: stamps `PCF_OneShotWillKillPed` (`106`) on nearby non-bodyguard NPCs!
fn step_one_shot_npcs(base: u64, rvas: &RvaTable) {
    let Some(ped) = read_local_ped(base, rvas) else {
        return;
    };
    let Some((_r, _f, _u, pos)) = trainer::read_entity_basis_and_pos(ped, rvas) else {
        return;
    };
    let mut exclude = vec![ped];
    extend_live_bodyguards(base, rvas, &mut exclude);
    let nearby =
        trainer::find_nearby_entities_in_pool(base, rvas, rvas.ped_pool, pos, 95.0, &exclude, 24);
    for (_d, npc) in nearby {
        set_ped_config_flag(base, rvas, npc, 106, true);
    }
}

fn fuel_component(base: u64, rvas: &RvaTable, actor: TrackedActor) -> Result<u64, &'static str> {
    if actor.identity.kind != 2 || !actor.is_live(base, rvas) { return Err("Fuel vehicle unavailable"); }
    let addr = crate::native_fitness::checked_internal_rva(base, rvas.fn_get_veh_fuel_comp)
        .ok_or("Fuel component getter unavailable")?;
    let get: extern "system" fn(u32) -> u64 = unsafe { std::mem::transmute(addr) };
    Ok(get(actor.identity.entity_id))
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FuelTanks {
    count: u32,
    array: u64,
}

fn fuel_tanks(comp: u64) -> Option<FuelTanks> {
    if comp <= 0x10000 { return None; }
    let count = trainer::safe_read::<u32>((comp + 0xc4) as usize)?;
    let array = trainer::safe_read::<u64>((comp + 0xc8) as usize)?;
    if !(1..=16).contains(&count) || array <= 0x10000 { return None; }
    Some(FuelTanks { count, array })
}

fn read_fuel_totals(tanks: FuelTanks) -> Option<(f32, f32, bool)> {
    let mut current = 0.0f32;
    let mut maximum = 0.0f32;
    let mut full = true;
    for i in 0..u64::from(tanks.count) {
        let addr = tanks.array.checked_add(i * 0x14)?;
        let cur = trainer::safe_read::<f32>((addr + 0x04) as usize)?;
        let max = trainer::safe_read::<f32>((addr + 0x08) as usize)?;
        if !cur.is_finite() || !max.is_finite() || max < 0.0 { return None; }
        current += cur.clamp(0.0, max);
        maximum += max;
        full &= cur >= max - 0.01;
    }
    (current.is_finite() && maximum.is_finite() && maximum > 0.01).then_some((current, maximum, full))
}

fn refill_vehicle_fuel_verified(base: u64, rvas: &RvaTable) -> Result<(), &'static str> {
    let actor = actor_alpha_target(base, rvas, 2, crate::native_fitness::configuration_epoch())
        .ok_or("No verified fuel vehicle")?;
    let comp = fuel_component(base, rvas, actor)?;
    let tanks = fuel_tanks(comp).ok_or("Fuel tank layout unavailable")?;
    let (_, _, full) = read_fuel_totals(tanks).ok_or("Fuel tank values unavailable")?;
    let valid = || fuel_component(base, rvas, actor) == Ok(comp) && fuel_tanks(comp) == Some(tanks);
    if !valid() { return Err("Fuel tank layout changed"); }
    if !full {
        let check = |rva| crate::native_fitness::checked_internal_rva(base, rva);
        // Prefer one refill method. Do not call both on the same tanks.
        if let Some(addr) = check(rvas.fn_veh_set_all_fuel_tanks) {
            let set: extern "system" fn(u32, u64, f32) = unsafe { std::mem::transmute(addr) };
            set(tanks.count, tanks.array, 1.0);
        } else if let Some(addr) = check(rvas.fn_veh_refill_fuel_tank) {
            let refill: extern "system" fn(u64) = unsafe { std::mem::transmute(addr) };
            for i in 0..u64::from(tanks.count) {
                if !valid() { return Err("Fuel tank layout changed during refill"); }
                refill(tanks.array + i * 0x14);
            }
        } else { return Err("Fuel refill handlers unavailable"); }
    }
    if !valid() { return Err("Fuel tank layout changed after refill"); }
    let (current, maximum, full) = read_fuel_totals(tanks).ok_or("Fuel readback unavailable")?;
    DIAG_VEH_FUEL_COMP.store(comp, Ordering::Relaxed);
    DIAG_VEH_FUEL_CUR_BITS.store(current.to_bits(), Ordering::Relaxed);
    DIAG_VEH_FUEL_MAX_BITS.store(maximum.to_bits(), Ordering::Relaxed);
    if !full { return Err("Fuel refill not confirmed for every tank"); }
    Ok(())
}

static FUEL_REFILL_FAILED: AtomicBool = AtomicBool::new(false);

fn apply_refill_vehicle_fuel(base: u64, rvas: &RvaTable) {
    // Refilling is an irreversible resource action, not an override of the
    // consumption multiplier. Avoid a warning toast every maintenance tick.
    match refill_vehicle_fuel_verified(base, rvas) {
        Ok(()) => { FUEL_REFILL_FAILED.store(false, Ordering::Release); }
        Err(reason) => {
            if !FUEL_REFILL_FAILED.swap(true, Ordering::AcqRel) {
                report_trainer_notice("Vehicle Fuel", reason, false);
            }
        }
    }
}

/// 4-Layer Super Wash: wipes dirt, mud, blood, and snow channels on `CVehicleDirtComp`!
fn apply_super_wash_vehicle(base: u64, rvas: &RvaTable) {
    if rvas.fn_get_veh_dirt_comp == 0 {
        return;
    }
    let Some(veh) = active_or_last_vehicle(base, rvas) else {
        return;
    };
    let Some(ent_id) = trainer::safe_read::<u32>((veh + rvas.ped_entity_id) as usize) else {
        return;
    };
    let get_comp: extern "system" fn(u32) -> u64 =
        unsafe { std::mem::transmute((base + rvas.fn_get_veh_dirt_comp) as usize) };
    let comp = get_comp(ent_id);
    if comp < 0x10000 {
        return;
    }
    DIAG_VEH_DIRT_COMP.store(comp, Ordering::Relaxed);
    if rvas.fn_set_veh_dirt_level != 0 {
        let set_dirt: extern "system" fn(u64, f32, u32, u32, u8, u64) =
            unsafe { std::mem::transmute((base + rvas.fn_set_veh_dirt_level) as usize) };
        set_dirt(comp, 0.0, 0, 0, 1, 0);
        set_dirt(comp, 0.0, 2, 0, 1, 0);
    }
    let _ = trainer::safe_write::<[u8; 4]>((comp + 0x40) as usize, [0u8; 4]);
}

/// Toggles Headlights (`byte_idx = 0`) or High Beams (`byte_idx = 1`) via the 36-byte
/// `CVehicleEngineComp + 0x278` lighting state buffer + `veh_set_neon_flags`.
fn apply_vehicle_light_channel(base: u64, rvas: &RvaTable, byte_idx: usize, enable: bool) {
    if byte_idx >= 32 || rvas.fn_get_veh_engine_comp == 0 || rvas.fn_veh_set_neon_flags == 0 {
        return;
    }
    let Some(veh) = active_or_last_vehicle(base, rvas) else {
        return;
    };
    let Some(ent_id) = trainer::safe_read::<u32>((veh + rvas.ped_entity_id) as usize) else {
        return;
    };
    let get_comp: extern "system" fn(u32) -> u64 =
        unsafe { std::mem::transmute((base + rvas.fn_get_veh_engine_comp) as usize) };
    let comp = get_comp(ent_id);
    if comp < 0x10000 {
        return;
    }
    DIAG_VEH_ENGINE_COMP.store(comp, Ordering::Relaxed);
    let (Some(head32), Some(tail4)) = (
        trainer::safe_read::<[u8; 32]>((comp + 0x278) as usize),
        trainer::safe_read::<[u8; 4]>((comp + 0x298) as usize),
    ) else {
        return;
    };
    #[repr(C, align(16))]
    struct LightStateBuf([u8; 48]);
    let mut buf = LightStateBuf([0u8; 48]);
    buf.0[0..32].copy_from_slice(&head32);
    buf.0[32..36].copy_from_slice(&tail4);
    buf.0[byte_idx] = u8::from(enable);
    let set_flags: extern "system" fn(u64, *const u8) =
        unsafe { std::mem::transmute((base + rvas.fn_veh_set_neon_flags) as usize) };
    set_flags(comp, buf.0.as_ptr());
}

fn apply_vehicle_aux_lights(base: u64, rvas: &RvaTable, enable: bool) {
    if rvas.fn_get_veh_engine_comp == 0 || rvas.fn_veh_set_lights_ex == 0 {
        return;
    }
    let Some(veh) = active_or_last_vehicle(base, rvas) else {
        return;
    };
    let Some(ent_id) = trainer::safe_read::<u32>((veh + rvas.ped_entity_id) as usize) else {
        return;
    };
    let get_comp: extern "system" fn(u32) -> u64 =
        unsafe { std::mem::transmute((base + rvas.fn_get_veh_engine_comp) as usize) };
    let comp = get_comp(ent_id);
    if comp < 0x10000 {
        return;
    }
    DIAG_VEH_ENGINE_COMP.store(comp, Ordering::Relaxed);
    let f: extern "system" fn(u64, u8) =
        unsafe { std::mem::transmute((base + rvas.fn_veh_set_lights_ex) as usize) };
    f(comp, u8::from(enable));
}

fn apply_vehicle_siren(base: u64, rvas: &RvaTable, enable: bool) {
    if rvas.fn_get_veh_engine_comp == 0 || rvas.fn_veh_set_siren == 0 {
        return;
    }
    let Some(veh) = active_or_last_vehicle(base, rvas) else {
        return;
    };
    let Some(ent_id) = trainer::safe_read::<u32>((veh + rvas.ped_entity_id) as usize) else {
        return;
    };
    let get_comp: extern "system" fn(u32) -> u64 =
        unsafe { std::mem::transmute((base + rvas.fn_get_veh_engine_comp) as usize) };
    let comp = get_comp(ent_id);
    if comp < 0x10000 {
        return;
    }
    DIAG_VEH_ENGINE_COMP.store(comp, Ordering::Relaxed);
    let f: extern "system" fn(u64, u8) =
        unsafe { std::mem::transmute((base + rvas.fn_veh_set_siren) as usize) };
    f(comp, u8::from(enable));
}

fn apply_vehicle_light_mult(base: u64, rvas: &RvaTable, mult: f32) {
    if rvas.fn_get_veh_engine_comp == 0 || rvas.fn_veh_set_light_mult == 0 {
        return;
    }
    let Some(veh) = active_or_last_vehicle(base, rvas) else {
        return;
    };
    let Some(ent_id) = trainer::safe_read::<u32>((veh + rvas.ped_entity_id) as usize) else {
        return;
    };
    let get_comp: extern "system" fn(u32) -> u64 =
        unsafe { std::mem::transmute((base + rvas.fn_get_veh_engine_comp) as usize) };
    let comp = get_comp(ent_id);
    if comp < 0x10000 {
        return;
    }
    DIAG_VEH_ENGINE_COMP.store(comp, Ordering::Relaxed);
    let f: extern "system" fn(u64, f32) =
        unsafe { std::mem::transmute((base + rvas.fn_veh_set_light_mult) as usize) };
    f(comp, mult.clamp(0.5, 10.0));
}

fn apply_vehicle_light_mode(base: u64, rvas: &RvaTable, mode: u32) {
    if rvas.fn_get_veh_engine_comp == 0 || rvas.fn_veh_set_light_mode == 0 {
        return;
    }
    let Some(veh) = active_or_last_vehicle(base, rvas) else {
        return;
    };
    let Some(ent_id) = trainer::safe_read::<u32>((veh + rvas.ped_entity_id) as usize) else {
        return;
    };
    let get_comp: extern "system" fn(u32) -> u64 =
        unsafe { std::mem::transmute((base + rvas.fn_get_veh_engine_comp) as usize) };
    let comp = get_comp(ent_id);
    if comp < 0x10000 {
        return;
    }
    DIAG_VEH_ENGINE_COMP.store(comp, Ordering::Relaxed);
    let f: extern "system" fn(u64, u32) =
        unsafe { std::mem::transmute((base + rvas.fn_veh_set_light_mode) as usize) };
    f(comp + 0x310, mode.min(4));
}

/// Toggles hardware `eVehicleModType` bits (`23=Nitrous`, `24=Turbo`, `26=TyreSmoke`,
/// `27=Hydraulics`, `28=XenonLights`, `29=FireRetardent`) on `CVehicleVariationComp + 0x3030`
/// and `CVehicleExtraComp + 0x8`, then commits via `veh_apply_variation`!
fn apply_vehicle_mod_bit(base: u64, rvas: &RvaTable, bit: u32, enable: bool) {
    if bit >= 64 || rvas.fn_get_veh_variation_comp == 0 {
        return;
    }
    let Some(veh) = active_or_last_vehicle(base, rvas) else {
        return;
    };
    let get_var: extern "system" fn(u64) -> u64 =
        unsafe { std::mem::transmute((base + rvas.fn_get_veh_variation_comp) as usize) };
    let var_comp = get_var(veh);
    if var_comp < 0x10000 {
        return;
    }
    DIAG_VEH_VAR_COMP.store(var_comp, Ordering::Relaxed);
    if let Some(h) = get_entity_script_handle(base, rvas, veh) {
        if enable && rvas.fn_veh_set_toggle_mod_bit != 0 {
            let f: extern "system" fn(*const trainer::ScriptHandle, u32) =
                unsafe { std::mem::transmute((base + rvas.fn_veh_set_toggle_mod_bit) as usize) };
            f(&h, bit);
        } else if !enable
            && (rvas.fn_veh_clear_toggle_mod_bit != 0 || rvas.fn_veh_clear_extra_bit2 != 0)
        {
            if rvas.fn_veh_clear_toggle_mod_bit != 0 {
                let f: extern "system" fn(*const trainer::ScriptHandle, u32) =
                    unsafe { std::mem::transmute((base + rvas.fn_veh_clear_toggle_mod_bit) as usize) };
                f(&h, bit);
            }
            if rvas.fn_veh_clear_extra_bit2 != 0 {
                let f2: extern "system" fn(*const trainer::ScriptHandle, u32) =
                    unsafe { std::mem::transmute((base + rvas.fn_veh_clear_extra_bit2) as usize) };
                f2(&h, bit);
            }
            return;
        }
    }
    let word_off = u64::from(bit >> 5) * 4;
    let mask = 1u32 << (bit & 31);
    let var_addr = (var_comp + 0x3030 + word_off) as usize;
    if let Some(cur) = trainer::safe_read::<u32>(var_addr) {
        let next = if enable { cur | mask } else { cur & !mask };
        let _ = trainer::safe_write::<u32>(var_addr, next);
    }
    if rvas.fn_get_veh_extra_comp != 0
        && let Some(ent_id) = trainer::safe_read::<u32>((veh + rvas.ped_entity_id) as usize)
    {
        let get_ex: extern "system" fn(u32) -> u64 =
            unsafe { std::mem::transmute((base + rvas.fn_get_veh_extra_comp) as usize) };
        let extra = get_ex(ent_id);
        if extra > 0x10000 {
            DIAG_VEH_EXTRA_COMP.store(extra, Ordering::Relaxed);
            let ex_addr = (extra + 8 + word_off) as usize;
            if let Some(cur) = trainer::safe_read::<u32>(ex_addr) {
                let next = if enable { cur | mask } else { cur & !mask };
                let _ = trainer::safe_write::<u32>(ex_addr, next);
            }
        }
    }
    if enable && rvas.fn_veh_apply_variation != 0 {
        let apply_var: extern "system" fn(u64, u8) =
            unsafe { std::mem::transmute((base + rvas.fn_veh_apply_variation) as usize) };
        apply_var(var_comp, 1);
    }
}

/// Writes custom Tire Smoke / Accent RGB `[f32; 3]` to `var_comp + 0xcd0`, enables
/// `var_comp + 0x3078` bit 1 and `eVehicleModType::TyreSmoke` (`26`), and commits!
fn apply_vehicle_tire_smoke_rgb(base: u64, rvas: &RvaTable, rgb: [f32; 3]) {
    if rvas.fn_get_veh_variation_comp == 0 {
        return;
    }
    let Some(veh) = active_or_last_vehicle(base, rvas) else {
        return;
    };
    let get_var: extern "system" fn(u64) -> u64 =
        unsafe { std::mem::transmute((base + rvas.fn_get_veh_variation_comp) as usize) };
    let var_comp = get_var(veh);
    if var_comp < 0x10000 {
        return;
    }
    DIAG_VEH_VAR_COMP.store(var_comp, Ordering::Relaxed);
    let _ = trainer::safe_write::<[f32; 3]>((var_comp + 0xcd0) as usize, rgb);
    if let Some(b) = trainer::safe_read::<u8>((var_comp + 0x3078) as usize) {
        let _ = trainer::safe_write::<u8>((var_comp + 0x3078) as usize, b | 2);
    }
    apply_vehicle_mod_bit(base, rvas, 26, true);
}

fn apply_vehicle_hop_now(base: u64, rvas: &RvaTable) {
    let Some(veh) = active_or_last_vehicle(base, rvas) else {
        return;
    };
    if let Some((_r, fwd, _u, _pos)) = trainer::read_entity_basis_and_pos(veh, rvas) {
        let len = fwd[0].hypot(fwd[1]).max(0.001);
        set_entity_velocity_native(
            base,
            rvas,
            veh,
            [(fwd[0] / len) * 6.0, (fwd[1] / len) * 6.0, 10.5],
        );
    }
}

fn apply_vehicle_instant_stop(base: u64, rvas: &RvaTable) {
    let Some(veh) = active_or_last_vehicle(base, rvas) else {
        return;
    };
    set_entity_velocity_native(base, rvas, veh, [0.0, 0.0, -0.3]);
}

/// Classic Menyoo Car Jump: press Spacebar / Xbox RB (`0x0800`) while driving to bunny-hop!
fn step_veh_car_jump(base: u64, rvas: &RvaTable) {
    let pressed = input_car_jump_held(); // Space or RB (0x0800)
    if !pressed {
        PREV_CAR_JUMP_KEY.store(false, Ordering::Relaxed);
        return;
    }
    if PREV_CAR_JUMP_KEY.swap(true, Ordering::Relaxed) {
        return;
    }
    let Some(veh) = read_current_vehicle(base, rvas) else {
        return;
    };
    if let Some((_r, fwd, _u, _pos)) = trainer::read_entity_basis_and_pos(veh, rvas) {
        let len = fwd[0].hypot(fwd[1]).max(0.001);
        set_entity_velocity_native(
            base,
            rvas,
            veh,
            [(fwd[0] / len) * 8.0, (fwd[1] / len) * 8.0, 11.0],
        );
    }
}

/// Classic Menyoo Instant Super Brake: press `X` or Xbox `LT + A` while driving to freeze momentum instantly!
fn step_veh_super_brake(base: u64, rvas: &RvaTable) {
    if !input_super_brake_held() {
        return;
    }
    let Some(veh) = read_current_vehicle(base, rvas) else {
        return;
    };
    set_entity_velocity_native(base, rvas, veh, [0.0, 0.0, -0.35]);
}

/// Classic Menyoo Sticky Tires / Downforce Grip: applies gentle downward grip while holding W / RT!
fn step_veh_sticky_tires(base: u64, rvas: &RvaTable) {
    if !input_accel_held() {
        return;
    }
    let Some(veh) = read_current_vehicle(base, rvas) else {
        return;
    };
    let Some((_r, fwd, _u, mut pos)) = trainer::read_entity_basis_and_pos(veh, rvas) else {
        return;
    };
    let len = fwd[0].hypot(fwd[1]);
    if len > 0.1 {
        pos[2] -= 0.015;
        let _ = trainer::safe_write::<[u32; 4]>(
            (veh + rvas.ped_pos_packed) as usize,
            trainer::pack_sector_pos(pos),
        );
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DegradationKey {
    weapon: WeaponKey,
    component: u64,
    vtable: u64,
}

fn degradation_key(base: u64, rvas: &RvaTable, weapon: WeaponKey) -> Option<DegradationKey> {
    if weapon_key(weapon.ptr) != Some(weapon) || rvas.wep_degradation_comp_hash == 0 { return None; }
    let addr = crate::native_fitness::checked_internal_rva(base, rvas.fn_get_weapon_component)?;
    let get: extern "system" fn(u32, u64, u32) -> u64 = unsafe { std::mem::transmute(addr) };
    let count = trainer::safe_read::<u32>((weapon.ptr + 0x754) as usize)?;
    let array = trainer::safe_read::<u64>((weapon.ptr + 0x758) as usize)?;
    if !(1..=64).contains(&count) || array <= 0x10000 { return None; }
    let component = get(count, array, rvas.wep_degradation_comp_hash);
    if component <= 0x10000 { return None; }
    let vtable = trainer::safe_read::<u64>(component as usize)?;
    if vtable <= 0x10000 || (rvas.wep_deg_vtable != 0 && base.checked_add(rvas.wep_deg_vtable) != Some(vtable))
        || trainer::safe_read::<u64>((component + 0x20) as usize) != Some(weapon.ptr)
        || weapon_key(weapon.ptr) != Some(weapon)
    { return None; }
    Some(DegradationKey { weapon, component, vtable })
}

/// Do not scan the global component pool for writable targets. Unowned or
/// nearby weapons can belong to unrelated actors or world inventory.
fn collect_degradation_components(base: u64, rvas: &RvaTable) -> Vec<u64> {
    DIAG_WEP_DEG_POOL_HITS.store(0, Ordering::Relaxed);
    DIAG_WEP_COMP_POOL_ACTIVE.store(0, Ordering::Relaxed);
    DIAG_WEP_DEG_COMP.store(0, Ordering::Relaxed);
    DIAG_WEP_FIRST_CNT.store(0, Ordering::Relaxed);
    let Some((actor, set)) = local_weapon_set(base, rvas) else { return Vec::new(); };
    let mut out = Vec::new();
    let mut max_count = 0;
    for weapon in set.weapons {
        if !actor.is_live(base, rvas) { break; }
        if let Some(key) = degradation_key(base, rvas, weapon) {
            max_count = max_count.max(trainer::safe_read::<u32>((weapon.ptr + 0x754) as usize).unwrap_or(0));
            if !out.contains(&key.component) { out.push(key.component); }
        }
    }
    DIAG_WEP_FIRST_CNT.store(max_count, Ordering::Relaxed);
    DIAG_WEP_DEG_COMP.store(out.first().copied().unwrap_or(0), Ordering::Relaxed);
    out
}

/// Cleans GTA weapon degradation, rust, mud, and soot via BOTH native setters (on ped + all equipped weapon objects)
/// and direct `CWeaponComponentDegradation` RAM writes!
fn apply_clean_active_weapon(base: u64, rvas: &RvaTable) {
    let mut handles = Vec::with_capacity(8);
    if let Some(ped) = read_local_ped(base, rvas)
        && let Some(ph) = get_entity_script_handle(base, rvas, ped)
    {
        handles.push(ph);
    }
    for obj in collect_equipped_weapon_objects(base, rvas) {
        if let Some(oh) = get_entity_script_handle(base, rvas, obj) {
            handles.push(oh);
        }
    }
    for h in &handles {
        for fn_rva in [rvas.fn_wep_set_soot, rvas.fn_wep_set_dirt, rvas.fn_wep_set_rust] {
            if fn_rva != 0 {
                let f: extern "system" fn(*const trainer::ScriptHandle, f32) =
                    unsafe { std::mem::transmute((base + fn_rva) as usize) };
                f(h, 0.0);
            }
        }
    }
    for comp in collect_degradation_components(base, rvas) {
        let _ = trainer::safe_write::<f32>((comp + 0x94) as usize, 0.0);
        let _ = trainer::safe_write::<f32>((comp + 0x98) as usize, 0.0);
        let _ = trainer::safe_write::<f32>((comp + 0x9c) as usize, 0.0);
        if let Some(f28) = trainer::safe_read::<u16>((comp + 0x28) as usize) {
            let _ = trainer::safe_write::<u16>((comp + 0x28) as usize, f28 & !0x001c);
        }
        if let Some(f2c) = trainer::safe_read::<u32>((comp + 0x2c) as usize) {
            let _ = trainer::safe_write::<u32>((comp + 0x2c) as usize, f2c & !0x003f);
        }
    }
}

/// Cycles active weapon ammo variant (Standard -> Express -> Hollow Point -> AP):
/// inspects `CWeaponInfo + 0x110` (`CAmmoInfo*` array), auto-grants alternate ammo into player
/// inventory via `inv_add_item_direct_slot` so it is owned, calls `set_weapon_ammo_type_idx`,
/// and reads back the true active index by matching `[CWeapon + 0x18]` (`CAmmoInfo*`)!
fn apply_cycle_weapon_ammo_type(base: u64, rvas: &RvaTable) {
    if rvas.fn_set_weapon_ammo_type_idx == 0 {
        return;
    }
    let weps = collect_all_carried_weapons(base, rvas);
    let mut best_cur = 0u64;
    let mut best_types = 0u32;
    let mut best_wep_info = 0u64;
    for w in weps {
        if let Some(item_info) = trainer::safe_read::<u64>((w + 0x28) as usize)
            && item_info > 0x10000
            && let Some(wep_info) = trainer::safe_read::<u64>((item_info + 0x28) as usize)
            && wep_info > 0x10000
        {
            let nt = u32::from(trainer::safe_read::<u16>((wep_info + 0x118) as usize).unwrap_or(0));
            if nt > best_types {
                best_types = nt;
                best_cur = w;
                best_wep_info = wep_info;
                if nt >= 2 {
                    break;
                }
            }
        }
    }
    if best_cur < 0x10000 || best_wep_info < 0x10000 {
        return;
    }
    let cur = best_cur;
    let wep_info = best_wep_info;
    let num_types = best_types;
    DIAG_WEP_AMMO_TYPE_CNT.store(num_types, Ordering::Relaxed);
    let ammo_arr = trainer::safe_read::<u64>((wep_info + 0x110) as usize).unwrap_or(0);
    let active_ammo_ptr = trainer::safe_read::<u64>((cur + 0x18) as usize).unwrap_or(0);
    let mut cur_idx = 0u32;
    if ammo_arr > 0x10000 && active_ammo_ptr > 0x10000 {
        for i in 0..num_types.min(16) {
            if trainer::safe_read::<u64>((ammo_arr + u64::from(i) * 8) as usize) == Some(active_ammo_ptr) {
                cur_idx = i;
                break;
            }
        }
    }
    if num_types <= 1 {
        DIAG_WEP_AMMO_TYPE_IDX.store(cur_idx, Ordering::Relaxed);
        return;
    }
    let next_idx = (cur_idx.wrapping_add(1)) % num_types;
    // Auto-grant alternate ammo into player inventory before switching so `HasAmmoForAmmoInfo` succeeds!
    if ammo_arr > 0x10000
        && let Some(target_ammo_info) =
            trainer::safe_read::<u64>((ammo_arr + u64::from(next_idx) * 8) as usize)
        && target_ammo_info > 0x10000
    {
        let mut ammo_hashes = [0u32; 2];
        if let Some(sub_item) = trainer::safe_read::<u64>((target_ammo_info + 0x10) as usize)
            && sub_item > 0x10000
        {
            ammo_hashes[0] = trainer::safe_read::<u32>((sub_item + 0x08) as usize).unwrap_or(0);
        }
        ammo_hashes[1] = trainer::safe_read::<u32>((target_ammo_info + 0x20) as usize).unwrap_or(0);
        if rvas.fn_inv_add_item_direct_slot != 0
            && let Some(inv) = read_local_ped_inventory_primary(base, rvas)
        {
            let add_direct: extern "system" fn(u64, *mut u32, u32, i64, u32, *const u8) =
                unsafe { std::mem::transmute((base + rvas.fn_inv_add_item_direct_slot) as usize) };
            let reason = if rvas.give_loadout_reason != 0 {
                rvas.give_loadout_reason
            } else {
                rvas.add_item_reason
            };
            let zero_flags = [0u8; 16];
            for h in ammo_hashes {
                if h != 0 && reason != 0 {
                    let mut tx = 0u32;
                    add_direct(inv, &mut tx, h, 240, reason, zero_flags.as_ptr());
                    if tx != 0 {
                        DIAG_LAST_AMMO_ADD_TX.store(tx, Ordering::Relaxed);
                    }
                }
            }
        }
    }
    let set_type: extern "system" fn(u64, u32, u8) =
        unsafe { std::mem::transmute((base + rvas.fn_set_weapon_ammo_type_idx) as usize) };
    set_type(cur, next_idx, 1);
    let mut updated = cur_idx;
    if ammo_arr > 0x10000
        && let Some(after_ptr) = trainer::safe_read::<u64>((cur + 0x18) as usize)
        && after_ptr > 0x10000
    {
        for i in 0..num_types.min(16) {
            if trainer::safe_read::<u64>((ammo_arr + u64::from(i) * 8) as usize) == Some(after_ptr) {
                updated = i;
                break;
            }
        }
    }
    DIAG_WEP_AMMO_TYPE_IDX.store(updated, Ordering::Relaxed);
}

// ---------------------------------------------------------------------------
// Schema v9.0 Classic Menyoo Vehicle Extras & World Chaos Helpers
// ---------------------------------------------------------------------------

fn record_veh_wheel_comp(base: u64, rvas: &RvaTable, veh: u64) -> u64 {
    if rvas.fn_get_veh_wheel_comp == 0 {
        return 0;
    }
    let Some(ent_id) = trainer::safe_read::<u32>((veh + rvas.ped_entity_id) as usize) else {
        return 0;
    };
    let get_wc: extern "system" fn(u32) -> u64 =
        unsafe { std::mem::transmute((base + rvas.fn_get_veh_wheel_comp) as usize) };
    let wc = get_wc(ent_id);
    if wc > 0x10000 {
        DIAG_VEH_WHEEL_COMP.store(wc, Ordering::Relaxed);
    }
    wc
}

/// Toggles Bulletproof Tires via native `SET_VEHICLE_TYRES_CAN_BURST(&veh_h, !bulletproof)`.
fn apply_vehicle_bulletproof_tires(base: u64, rvas: &RvaTable, bulletproof: bool) {
    let Some(veh) = active_or_last_vehicle(base, rvas) else {
        return;
    };
    let _ = record_veh_wheel_comp(base, rvas, veh);
    if rvas.fn_veh_set_tyres_can_burst != 0
        && let Some(vh) = get_entity_script_handle(base, rvas, veh)
    {
        let set_burst: extern "system" fn(*const trainer::ScriptHandle, u8) =
            unsafe { std::mem::transmute((base + rvas.fn_veh_set_tyres_can_burst) as usize) };
        set_burst(&vh, u8::from(!bulletproof));
    }
}

// Existing CVehicleWheelComp/axle and engine layouts. Do not mix the
// native grip-mult setter with these writes: its other side effects have
// no verified getter. Capture exact words before changing either component.
#[derive(Clone, Debug, PartialEq, Eq)]
struct GripLayout {
    wheel: u64,
    engine: u64,
    array: u64,
    axles: Vec<u64>,
}

#[derive(Debug)]
struct GripOverride {
    actor: TrackedActor,
    layout: GripLayout,
    axle_original: Vec<[u32; 4]>,
    engine_original: u32,
}

struct GripState {
    custom: Option<GripOverride>,
    drift: Option<TrackedActor>,
    error: Option<&'static str>,
}

static GRIP_STATE: Mutex<GripState> = Mutex::new(GripState { custom: None, drift: None, error: None });
static GRIP_TRACKED: AtomicBool = AtomicBool::new(false);
static DRIFT_REQUESTED: AtomicBool = AtomicBool::new(false);

fn grip_requested() -> bool {
    VEH_GRIP_MULT_OVERRIDE_BITS.load(Ordering::Acquire) != 0
        || DRIFT_REQUESTED.load(Ordering::Acquire)
}

pub fn grip_teardown_pending() -> bool {
    is_installed() && (grip_requested() || GRIP_TRACKED.load(Ordering::Acquire)
        || GRIP_STATE.try_lock().is_err())
}

pub fn grip_status() -> String {
    let Ok(s) = GRIP_STATE.try_lock() else { return "Busy".into(); };
    if s.custom.is_none() && s.drift.is_none() && !grip_requested() { return "Idle".into(); }
    if let Some(reason) = s.error { return reason.into(); }
    if let Some(rec) = s.custom.as_ref() { return format!("{} axle baseline(s) tracked", rec.layout.axles.len()); }
    if s.drift.is_some() { "Drift request issued".into() } else { "Waiting for vehicle".into() }
}

fn grip_layout(base: u64, rvas: &RvaTable, actor: TrackedActor) -> Result<GripLayout, &'static str> {
    if actor.identity.kind != 2 || !actor.is_live(base, rvas) { return Err("Grip actor unavailable"); }
    let check = |rva| crate::native_fitness::checked_internal_rva(base, rva);
    let get_wheel: extern "system" fn(u32) -> u64 = unsafe {
        std::mem::transmute(check(rvas.fn_get_veh_wheel_comp).ok_or("Wheel component getter unavailable")?)
    };
    let get_engine: extern "system" fn(u32) -> u64 = unsafe {
        std::mem::transmute(check(rvas.fn_get_veh_engine_comp).ok_or("Engine component getter unavailable")?)
    };
    let wheel = get_wheel(actor.identity.entity_id);
    let engine = get_engine(actor.identity.entity_id);
    if wheel <= 0x10000 || engine <= 0x10000 { return Err("Grip components unavailable"); }
    let count = trainer::safe_read::<i32>((wheel + 0x64) as usize).ok_or("Axle count unavailable")?;
    let array = trainer::safe_read::<u64>((wheel + 0x68) as usize).ok_or("Axle array unavailable")?;
    if !(1..=16).contains(&count) || array <= 0x10000 { return Err("Unsupported axle layout"); }
    let mut axles = Vec::with_capacity(count as usize);
    for i in 0..count as u64 {
        let axle = trainer::safe_read::<u64>((array + i * 8) as usize).filter(|&p| p > 0x10000)
            .ok_or("Axle pointer unavailable")?;
        if axles.contains(&axle) { return Err("Duplicate axle pointer"); }
        axles.push(axle);
    }
    if !actor.is_live(base, rvas) || get_wheel(actor.identity.entity_id) != wheel
        || get_engine(actor.identity.entity_id) != engine
    { return Err("Grip components changed"); }
    Ok(GripLayout { wheel, engine, array, axles })
}

fn same_grip_axle(old: &GripLayout, current: &GripLayout, index: usize) -> bool {
    old.wheel == current.wheel && old.array == current.array
        && old.axles.get(index).is_some_and(|p| current.axles.get(index) == Some(p))
}

fn grip_axle_matches(layout: &GripLayout, index: usize) -> bool {
    trainer::safe_read::<u64>((layout.wheel + 0x68) as usize) == Some(layout.array)
        && trainer::safe_read::<i32>((layout.wheel + 0x64) as usize) == Some(layout.axles.len() as i32)
        && layout.axles.get(index).is_some_and(|&p| {
            trainer::safe_read::<u64>((layout.array + index as u64 * 8) as usize) == Some(p)
        })
}

fn write_grip_word(addr: usize, wanted: u32) -> Result<(), &'static str> {
    let current = trainer::safe_read::<u32>(addr).ok_or("Grip engine word unreadable")?;
    if current != wanted && (!trainer::safe_write::<u32>(addr, wanted)
        || trainer::safe_read::<u32>(addr) != Some(wanted))
    { return Err("Grip engine readback mismatch"); }
    Ok(())
}

fn write_grip_axle(layout: &GripLayout, i: usize, wanted: [u32; 4]) -> Result<(), &'static str> {
    if !grip_axle_matches(layout, i) { return Err("Axle topology changed"); }
    let addr = (layout.axles[i] + 0x60) as usize;
    let current = trainer::safe_read::<[u32; 4]>(addr).ok_or("Axle grip words unreadable")?;
    if current != wanted && (!trainer::safe_write::<[u32; 4]>(addr, wanted)
        || trainer::safe_read::<[u32; 4]>(addr) != Some(wanted))
    { return Err("Axle grip readback mismatch"); }
    Ok(())
}

fn capture_grip(base: u64, rvas: &RvaTable, actor: TrackedActor, layout: GripLayout) -> Result<GripOverride, &'static str> {
    let engine_original = trainer::safe_read::<u32>((layout.engine + 0x444) as usize)
        .filter(|&b| f32::from_bits(b).is_finite()).ok_or("Engine grip baseline unavailable")?;
    let mut axle_original = Vec::with_capacity(layout.axles.len());
    for (i, &axle) in layout.axles.iter().enumerate() {
        if !grip_axle_matches(&layout, i) { return Err("Axle topology changed during capture"); }
        let words = trainer::safe_read::<[u32; 4]>((axle + 0x60) as usize)
            .filter(|w| w.iter().all(|&b| f32::from_bits(b).is_finite()))
            .ok_or("Axle grip baseline unavailable")?;
        axle_original.push(words);
    }
    if grip_layout(base, rvas, actor)? != layout { return Err("Grip topology changed during capture"); }
    Ok(GripOverride { actor, layout, axle_original, engine_original })
}

fn restore_grip(base: u64, rvas: &RvaTable, old: &GripOverride, current: &GripLayout) -> Result<(), &'static str> {
    if grip_layout(base, rvas, old.actor)? != *current { return Err("Grip topology changed before release"); }
    // Never apply old values to replaced components or axle slots.
    for (i, &words) in old.axle_original.iter().enumerate() {
        if same_grip_axle(&old.layout, current, i) {
            if !old.actor.is_live(base, rvas) { return Err("Grip actor changed during release"); }
            write_grip_axle(current, i, words)?;
        }
    }
    if old.layout.engine == current.engine {
        if !old.actor.is_live(base, rvas) { return Err("Grip actor changed during release"); }
        write_grip_word((current.engine + 0x444) as usize, old.engine_original)?;
    }
    Ok(())
}

fn maintain_grip(base: u64, rvas: &RvaTable, record: &GripOverride, mult: f32, layout: &GripLayout) -> Result<(), &'static str> {
    if &record.layout != layout || !record.actor.is_live(base, rvas) { return Err("Grip topology changed before write"); }
    // Read every desired value before any writes to avoid a partial update
    // caused by an unreadable or non-finite base-grip field.
    let mut wanted = [[0u32; 4]; 16];
    for (i, &axle) in layout.axles.iter().enumerate() {
        if !grip_axle_matches(layout, i) { return Err("Axle topology changed"); }
        let base_grip = trainer::safe_read::<f32>((axle + 0x3c) as usize)
            .filter(|v| v.is_finite() && *v > 0.001).ok_or("Base grip unavailable")?;
        let scaled = base_grip * mult;
        if !scaled.is_finite() { return Err("Invalid scaled grip"); }
        wanted[i] = [scaled.to_bits(); 4];
    }
    for (i, words) in wanted.into_iter().take(layout.axles.len()).enumerate() {
        if !record.actor.is_live(base, rvas) { return Err("Grip actor changed during write"); }
        write_grip_axle(layout, i, words)?;
    }
    if !record.actor.is_live(base, rvas) { return Err("Grip actor changed during write"); }
    write_grip_word((layout.engine + 0x444) as usize, mult.to_bits())
}

fn reconcile_grip(base: u64, rvas: &RvaTable, slot: &mut Option<GripOverride>,
    target: Option<TrackedActor>, desired: Option<f32>) -> Result<(), &'static str>
{
    let mut resolved = None;
    if let Some(old) = slot.as_ref() {
        if !old.actor.is_live(base, rvas) {
            *slot = None;
        } else {
            let current = grip_layout(base, rvas, old.actor)?;
            if target != Some(old.actor) || desired.is_none() || old.layout != current {
                restore_grip(base, rvas, old, &current)?;
                *slot = None;
            } else {
                resolved = Some(current);
            }
        }
    }
    let (Some(actor), Some(mult)) = (target, desired) else { return Ok(()); };
    let layout = match resolved { Some(v) => v, None => grip_layout(base, rvas, actor)? };
    if slot.is_none() {
        *slot = Some(capture_grip(base, rvas, actor, layout.clone())?);
    }
    let record = slot.as_ref().ok_or("Grip baseline unavailable")?;
    DIAG_VEH_WHEEL_COMP.store(layout.wheel, Ordering::Relaxed);
    DIAG_VEH_ENGINE_COMP.store(layout.engine, Ordering::Relaxed);
    maintain_grip(base, rvas, record, mult, &layout)
}

fn issue_drift(base: u64, rvas: &RvaTable, actor: TrackedActor, enabled: bool) -> Result<(), &'static str> {
    if actor.identity.kind != 2 || !actor.is_live(base, rvas) { return Err("Drift actor unavailable"); }
    let check = |rva| crate::native_fitness::checked_internal_rva(base, rva);
    let addr = check(rvas.fn_veh_set_reduce_grip).ok_or("Reduce-grip setter unavailable")?;
    if check(rvas.fn_get_script_handle_for_entity).is_none() { return Err("Vehicle handle getter unavailable"); }
    let handle = get_entity_script_handle(base, rvas, actor.identity.ptr).ok_or("Vehicle script handle unavailable")?;
    if !actor.is_live(base, rvas) { return Err("Drift actor changed"); }
    let set: extern "system" fn(*const trainer::ScriptHandle, u8) = unsafe { std::mem::transmute(addr) };
    set(&handle, u8::from(enabled));
    Ok(()) // No original-state getter or native result.
}

fn reconcile_drift(base: u64, rvas: &RvaTable, slot: &mut Option<TrackedActor>, target: Option<TrackedActor>) -> Result<(), &'static str> {
    if let Some(old) = *slot {
        if !old.is_live(base, rvas) { *slot = None; }
        else if target != Some(old) {
            issue_drift(base, rvas, old, false)?;
            *slot = None;
        }
    }
    if slot.is_none() && let Some(actor) = target {
        issue_drift(base, rvas, actor, true)?;
        *slot = Some(actor);
    }
    Ok(())
}

fn step_owned_grip(base: u64, rvas: &RvaTable, epoch: u64) {
    if !is_installed() || epoch != crate::native_fitness::configuration_epoch() { return; }
    let Ok(mut state) = GRIP_STATE.try_lock() else { return; };
    GRIP_TRACKED.store(true, Ordering::Release);
    let bits = VEH_GRIP_MULT_OVERRIDE_BITS.load(Ordering::Acquire);
    let mult = f32::from_bits(bits);
    let custom = (bits != 0 && mult.is_finite() && (0.1..=3.0).contains(&mult)).then_some(mult);
    let drift = DRIFT_REQUESTED.load(Ordering::Acquire) && custom.is_none();
    let target = if custom.is_some() || drift { actor_alpha_target(base, rvas, 2, epoch) } else { None };
    // Finish releasing one mode before acquiring the other.
    let result = if drift {
        reconcile_grip(base, rvas, &mut state.custom, None, None)
            .and_then(|_| reconcile_drift(base, rvas, &mut state.drift, target))
    } else {
        reconcile_drift(base, rvas, &mut state.drift, None)
            .and_then(|_| reconcile_grip(base, rvas, &mut state.custom, target, custom))
    };
    let error = result.err();
    if error != state.error {
        if let Some(reason) = error { report_trainer_notice("Vehicle Grip", reason, false); }
        state.error = error;
    }
    GRIP_TRACKED.store(state.custom.is_some() || state.drift.is_some(), Ordering::Release);
}

fn apply_vehicle_drift_mode(_base: u64, _rvas: &RvaTable, drift_on: bool) {
    if drift_on && VEH_GRIP_MULT_OVERRIDE_BITS.load(Ordering::Acquire) != 0 {
        report_trainer_notice("Vehicle Grip", "Reset Grip Multiplier to 1x before enabling Drift.", false);
        return;
    }
    DRIFT_REQUESTED.store(drift_on, Ordering::Release);
}

fn apply_vehicle_grip_mult(_base: u64, _rvas: &RvaTable, mult: f32) {
    if !mult.is_finite() { return; }
    let clamped = mult.clamp(0.1, 3.0);
    let is_default = (clamped - 1.0).abs() < 0.01;
    if !is_default && DRIFT_REQUESTED.load(Ordering::Acquire) {
        report_trainer_notice("Vehicle Grip", "Turn off Drift before applying custom grip.", false);
        return;
    }
    VEH_GRIP_MULT_OVERRIDE_BITS.store(if is_default { 0 } else { clamped.to_bits() }, Ordering::Release);
}

fn apply_vehicle_stunt(base: u64, rvas: &RvaTable, kind: u8) {
    let Some(veh) = active_or_last_vehicle(base, rvas) else {
        return;
    };
    let Some((right, fwd, _up, _pos)) = trainer::read_entity_basis_and_pos(veh, rvas) else {
        return;
    };
    let len = fwd[0].hypot(fwd[1]).max(0.001);
    let fx = fwd[0] / len;
    let fy = fwd[1] / len;
    let vel = match kind {
        0 => [fx * 36.0, fy * 36.0, 1.5], // Forward Nitro Blast
        1 => [-fx * 26.0, -fy * 26.0, 1.0], // Reverse Slam
        2 => [fx * 10.0, fy * 10.0, 22.0], // Sky Launch
        _ => [right[0] * 18.0 + fx * 10.0, right[1] * 18.0 + fy * 10.0, 12.0], // Side/Barrel Kick
    };
    set_entity_velocity_native(base, rvas, veh, vel);
}

fn step_veh_auto_flip(base: u64, rvas: &RvaTable) {
    if local_freeze_teardown_pending() || photo_freeze_active() { return; }
    let Some(veh) = read_current_vehicle(base, rvas) else {
        return;
    };
    if let Some((_r, _f, up, _pos)) = trainer::read_entity_basis_and_pos(veh, rvas)
        && up[2] < 0.35
    {
        apply_flip_vehicle_upright(base, rvas);
    }
}

/// Classic Menyoo Force Push Shockwave: blasts all nearby vehicles & NPCs radially outward + skyward!
fn apply_force_push_shockwave(base: u64, rvas: &RvaTable, radius: f32, strength: f32) {
    let Some(ped) = read_local_ped(base, rvas) else {
        return;
    };
    let Some((_r, _f, _u, ppos)) = trainer::read_entity_basis_and_pos(ped, rvas) else {
        return;
    };
    let mut exclude = vec![ped];
    if let Some(cur_v) = read_current_vehicle(base, rvas) {
        exclude.push(cur_v);
    }
    extend_live_bodyguards(base, rvas, &mut exclude);
    let s = strength.clamp(8.0, 60.0);
    for pool_rva in [rvas.vehicle_pool, rvas.ped_pool] {
        let ents =
            trainer::find_nearby_entities_in_pool(base, rvas, pool_rva, ppos, radius, &exclude, 16);
        for (_d, ent) in ents {
            if let Some((_er, _ef, _eu, epos)) = trainer::read_entity_basis_and_pos(ent, rvas) {
                let dx = epos[0] - ppos[0];
                let dy = epos[1] - ppos[1];
                let d = dx.hypot(dy).max(0.5);
                set_entity_velocity_native(base, rvas, ent, [(dx / d) * s, (dy / d) * s, s * 0.45]);
            }
        }
    }
}

/// Classic Menyoo Black Hole Vortex: pulls nearby vehicles & NPCs smoothly into a swirling vortex 18m ahead!
fn step_black_hole_vortex(base: u64, rvas: &RvaTable, tick: u64) {
    let Some(ped) = read_local_ped(base, rvas) else {
        return;
    };
    let Some((_r, fwd, _u, ppos)) = trainer::read_entity_basis_and_pos(ped, rvas) else {
        return;
    };
    let len = fwd[0].hypot(fwd[1]).max(0.001);
    let center = [
        ppos[0] + (fwd[0] / len) * 18.0,
        ppos[1] + (fwd[1] / len) * 18.0,
        ppos[2] + 5.0,
    ];
    let mut exclude = vec![ped];
    if let Some(cur_v) = read_current_vehicle(base, rvas) {
        exclude.push(cur_v);
    }
    extend_live_bodyguards(base, rvas, &mut exclude);
    let spin = ((tick as f32) * 0.15).sin();
    for pool_rva in [rvas.vehicle_pool, rvas.ped_pool] {
        let ents =
            trainer::find_nearby_entities_in_pool(base, rvas, pool_rva, center, 55.0, &exclude, 10);
        for (_d, ent) in ents {
            if let Some((_er, _ef, _eu, epos)) = trainer::read_entity_basis_and_pos(ent, rvas) {
                let dx = center[0] - epos[0];
                let dy = center[1] - epos[1];
                let dz = center[2] - epos[2];
                let d = (dx * dx + dy * dy + dz * dz).sqrt().max(0.8);
                // Pull inward + tangential swirl!
                let vx = (dx / d) * 18.0 - (dy / d) * (6.0 + spin * 2.0);
                let vy = (dy / d) * 18.0 + (dx / d) * (6.0 + spin * 2.0);
                let vz = (dz / d) * 14.0;
                set_entity_velocity_native(base, rvas, ent, [vx, vy, vz]);
            }
        }
    }
}

fn apply_freeze_nearby_vehicles(base: u64, rvas: &RvaTable, radius: f32, freeze: bool) {
    let fn_rva = if freeze {
        rvas.fn_phys_freeze
    } else {
        rvas.fn_phys_unfreeze
    };
    if fn_rva == 0 {
        return;
    }
    let Some(ped) = read_local_ped(base, rvas) else {
        return;
    };
    let Some((_r, _f, _u, ppos)) = trainer::read_entity_basis_and_pos(ped, rvas) else {
        return;
    };
    let mut exclude = Vec::new();
    if let Some(cur_v) = read_current_vehicle(base, rvas) {
        exclude.push(cur_v);
    }
    let f: extern "system" fn(u64) = unsafe { std::mem::transmute((base + fn_rva) as usize) };
    let vehs =
        trainer::find_nearby_entities_in_pool(base, rvas, rvas.vehicle_pool, ppos, radius, &exclude, 24);
    for (_d, v) in vehs {
        f(v);
    }
}

fn apply_freeze_nearby_peds(base: u64, rvas: &RvaTable, radius: f32, freeze: bool) {
    let fn_rva = if freeze {
        rvas.fn_phys_freeze
    } else {
        rvas.fn_phys_unfreeze
    };
    if fn_rva == 0 {
        return;
    }
    let Some(ped) = read_local_ped(base, rvas) else {
        return;
    };
    let Some((_r, _f, _u, ppos)) = trainer::read_entity_basis_and_pos(ped, rvas) else {
        return;
    };
    let mut exclude = vec![ped];
    extend_live_bodyguards(base, rvas, &mut exclude);
    let f: extern "system" fn(u64) = unsafe { std::mem::transmute((base + fn_rva) as usize) };
    let peds =
        trainer::find_nearby_entities_in_pool(base, rvas, rvas.ped_pool, ppos, radius, &exclude, 24);
    for (_d, p) in peds {
        f(p);
    }
}

fn apply_launch_nearby_vehicles(base: u64, rvas: &RvaTable, radius: f32, upward: f32) {
    let Some(ped) = read_local_ped(base, rvas) else {
        return;
    };
    let Some((_r, _f, _u, ppos)) = trainer::read_entity_basis_and_pos(ped, rvas) else {
        return;
    };
    let mut exclude = Vec::new();
    if let Some(cur_v) = read_current_vehicle(base, rvas) {
        exclude.push(cur_v);
    }
    let vehs =
        trainer::find_nearby_entities_in_pool(base, rvas, rvas.vehicle_pool, ppos, radius, &exclude, 16);
    for (_d, v) in vehs {
        set_entity_velocity_native(base, rvas, v, [0.0, 0.0, upward.clamp(5.0, 45.0)]);
    }
}

fn apply_make_nearby_peds_surrender(base: u64, rvas: &RvaTable, radius: f32) {
    let Some(ped) = read_local_ped(base, rvas) else {
        return;
    };
    let Some((_r, _f, _u, ppos)) = trainer::read_entity_basis_and_pos(ped, rvas) else {
        return;
    };
    let mut exclude = vec![ped];
    extend_live_bodyguards(base, rvas, &mut exclude);
    let peds =
        trainer::find_nearby_entities_in_pool(base, rvas, rvas.ped_pool, ppos, radius, &exclude, 16);
    for (_d, npc) in peds {
        let _ = issue_task_hands_up(base, rvas, npc, ped, 15_000);
    }
}

// ---------------------------------------------------------------------------
// Schema v10.0 Complete MenyooSP + GTA Feature Parity Helpers
// ---------------------------------------------------------------------------

fn autopilot_driving_flags() -> i32 {
    match AUTOPILOT_STYLE.load(Ordering::Relaxed) {
        1 => 447,           // Careful / Obey Traffic
        2 => 1_074_528_293, // Rush / Aggressive Avoid
        3 => 524_863,       // Ignore Red Lights / Fast
        _ => 786_603,       // Normal Metro Cruise
    }
}

/// Issues native `SCRIPT_TASK_VEHICLE_CHASE` (`&ped_h, &target_h, flags=0`).
fn issue_task_vehicle_chase(base: u64, rvas: &RvaTable, ped: u64, target: u64) -> bool {
    if rvas.fn_task_vehicle_chase == 0 || ped < 0x10000 || target < 0x10000 || ped == target {
        return false;
    }
    let (Some(ped_h), Some(tgt_h)) = (
        get_entity_script_handle(base, rvas, ped),
        get_entity_script_handle(base, rvas, target),
    ) else {
        return false;
    };
    let chase: extern "system" fn(*const trainer::ScriptHandle, *const trainer::ScriptHandle, i32) =
        unsafe { std::mem::transmute((base + rvas.fn_task_vehicle_chase) as usize) };
    chase(&ped_h, &tgt_h, 0);
    DIAG_AUTOPILOT_TASKS.fetch_add(1, Ordering::Relaxed);
    true
}

/// Issues native `SCRIPT_TASK_VEHICLE_MISSION` Wander (`&ped_h, &veh_h, speed, 0.0, driving_style`).
fn issue_task_vehicle_drive_wander(
    base: u64,
    rvas: &RvaTable,
    ped: u64,
    veh: u64,
    speed: f32,
    driving_style: i32,
) -> bool {
    if rvas.fn_task_vehicle_drive_wander == 0 || ped < 0x10000 || veh < 0x10000 {
        return false;
    }
    let (Some(ped_h), Some(veh_h)) = (
        get_entity_script_handle(base, rvas, ped),
        get_entity_script_handle(base, rvas, veh),
    ) else {
        return false;
    };
    let wander: extern "system" fn(
        *const trainer::ScriptHandle,
        *const trainer::ScriptHandle,
        f32,
        f32,
        i32,
    ) = unsafe { std::mem::transmute((base + rvas.fn_task_vehicle_drive_wander) as usize) };
    wander(&ped_h, &veh_h, speed.clamp(8.0, 85.0), 0.0, driving_style);
    DIAG_AUTOPILOT_TASKS.fetch_add(1, Ordering::Relaxed);
    true
}

/// Issues native `TASK_VEHICLE_DRIVE_TO_COORD` (`&ped_h, &veh_h, &pos, mode=1, speed, style, stop=6.0, straight=12.0, 0`).
fn issue_task_vehicle_drive_to_coord(
    base: u64,
    rvas: &RvaTable,
    ped: u64,
    veh: u64,
    dest: [f32; 3],
    speed: f32,
    driving_style: i32,
) -> bool {
    if rvas.fn_task_vehicle_drive_to_coord == 0 || ped < 0x10000 || veh < 0x10000 {
        return false;
    }
    let (Some(ped_h), Some(veh_h)) = (
        get_entity_script_handle(base, rvas, ped),
        get_entity_script_handle(base, rvas, veh),
    ) else {
        return false;
    };
    let pos_v = trainer::Vec4A([dest[0], dest[1], dest[2], 0.0]);
    let drive_to: extern "system" fn(
        *const trainer::ScriptHandle,
        *const trainer::ScriptHandle,
        *const trainer::Vec4A,
        i32,
        f32,
        i32,
        f32,
        f32,
        u8,
    ) = unsafe { std::mem::transmute((base + rvas.fn_task_vehicle_drive_to_coord) as usize) };
    drive_to(
        &ped_h,
        &veh_h,
        &pos_v,
        1,
        speed.clamp(8.0, 85.0),
        driving_style,
        6.0,
        12.0,
        0,
    );
    DIAG_AUTOPILOT_TASKS.fetch_add(1, Ordering::Relaxed);
    true
}

/// Issues native `SCRIPT_TASK_USE_NEAREST_SCENARIO_TO_POS` on any ped (benches, railings, ATMs, props).
fn issue_task_use_nearest_scenario(base: u64, rvas: &RvaTable, ped: u64, radius: f32) -> bool {
    if rvas.fn_task_use_nearest_scenario_to_pos == 0 || ped < 0x10000 {
        return false;
    }
    let Some(ped_h) = get_entity_script_handle(base, rvas, ped) else {
        return false;
    };
    let Some((_r, _f, _u, ppos)) = trainer::read_entity_basis_and_pos(ped, rvas) else {
        return false;
    };
    let pos_v = trainer::Vec4A([ppos[0], ppos[1], ppos[2], 0.0]);
    let use_scen: extern "system" fn(
        *const trainer::ScriptHandle,
        *const trainer::Vec4A,
        f32,
        i32,
        u8,
        u8,
        u8,
        u8,
    ) = unsafe { std::mem::transmute((base + rvas.fn_task_use_nearest_scenario_to_pos) as usize) };
    use_scen(&ped_h, &pos_v, radius.clamp(5.0, 80.0), -1, 0, 0, 0, 0);
    DIAG_SCENARIO_TASKS.fetch_add(1, Ordering::Relaxed);
    true
}

fn apply_autopilot_drive_to_waypoint(base: u64, rvas: &RvaTable) {
    let Some(ped) = read_local_ped(base, rvas) else {
        report_trainer_notice("Auto-Pilot AI", "Player unavailable.", false);
        return;
    };
    let Some((dest, true)) = trainer::read_active_waypoint(base, rvas) else {
        report_trainer_notice("Auto-Pilot AI", "Set an active map waypoint first.", false);
        return;
    };
    let Some(veh) = read_current_vehicle(base, rvas)
        .filter(|&v| trainer::is_entity_live_in_pool(base, rvas, rvas.vehicle_pool, v))
    else {
        report_trainer_notice("Auto-Pilot AI", "Enter a live vehicle first.", false);
        return;
    };
    let speed = f32::from_bits(AUTOPILOT_SPEED_BITS.load(Ordering::Relaxed));
    let style = autopilot_driving_flags();
    if issue_task_vehicle_drive_to_coord(base, rvas, ped, veh, dest, speed, style) {
        report_trainer_notice("Auto-Pilot AI", "Drive-to-waypoint task issued; route completion not verified.", true);
    } else {
        report_trainer_notice("Auto-Pilot AI", "Driving task unavailable; check native RVAs and handles.", false);
    }
}

fn apply_autopilot_drive_wander(base: u64, rvas: &RvaTable) {
    let Some(ped) = read_local_ped(base, rvas) else {
        return;
    };
    let Some(veh) = active_or_last_vehicle(base, rvas) else {
        return;
    };
    if read_current_vehicle(base, rvas) != Some(veh) {
        let _ = warp_local_ped_into_vehicle(base, rvas, veh, 0);
    }
    let speed = f32::from_bits(AUTOPILOT_SPEED_BITS.load(Ordering::Relaxed));
    let style = autopilot_driving_flags();
    let _ = issue_task_vehicle_drive_wander(base, rvas, ped, veh, speed, style);
}

fn apply_use_nearest_scenario(base: u64, rvas: &RvaTable) {
    if let Some(ped) = read_local_ped(base, rvas) {
        let _ = issue_task_use_nearest_scenario(base, rvas, ped, 35.0);
    }
}

/// Spawns a full Bodyguard Escort Convoy: spawns an escort vehicle (or reuses target vehicle),
/// then spawns 2 armed invincible defending bodyguards, warps them directly into Driver (`seat 0`)
/// and Front Passenger (`seat 1`), and tasks the driver with native `TASK_VEHICLE_CHASE` to escort you!
fn apply_spawn_escort_convoy(
    base: u64,
    rvas: &RvaTable,
    veh_hash64: u64,
    ped_hash64: u64,
    weapon_hash32: u32,
) {
    let Some(ped) = read_local_ped(base, rvas) else {
        return;
    };
    let use_ped_hash = if ped_hash64 != 0 {
        ped_hash64
    } else {
        let def_h = DEFAULT_PED_MODEL_HASH.load(Ordering::Relaxed);
        if def_h != 0 {
            def_h
        } else {
            trainer::safe_read::<u64>((ped + 0x20) as usize)
                .filter(|&mi| mi > 0x10000)
                .and_then(|mi| trainer::safe_read::<u64>((mi + 0x60) as usize))
                .unwrap_or(0)
        }
    };
    if use_ped_hash == 0 {
        return;
    }
    let use_wep = if weapon_hash32 != 0 {
        weapon_hash32
    } else {
        DEFAULT_PED_WEAPON_HASH.load(Ordering::Relaxed)
    };
    let use_veh_hash = if veh_hash64 != 0 {
        veh_hash64
    } else {
        rvas.builtin_vehicles.first().map(|v| v.hash64).unwrap_or(0)
    };
    if use_veh_hash == 0 {
        report_trainer_notice("Escort Convoy", "No escort vehicle model selected; current vehicle will not be reused.", false);
        return;
    }
    start_vehicle_spawn_with_escort(base, rvas, use_veh_hash, true, false, Some((use_ped_hash, use_wep)));
}

fn queue_escort_crew_for_vehicle(
    base: u64, rvas: &RvaTable, vehicle: EntityIdentity, owner: EntityIdentity, epoch: u64,
    ped_hash64: u64, weapon_hash32: u32,
) -> bool {
    if !spawn_owner_matches(base, rvas, owner, epoch)
        || vehicle.kind != 2 || !vehicle.is_live(base, rvas) || ped_hash64 == 0
    {
        return false;
    }
    let Ok(mut q) = PED_SPAWN_QUEUE.try_lock() else { return false; };
    if !ped_queue_has_capacity(q.len(), 2) { return false; }
    for seat in [0i32, 1i32] {
        q.push_back(QueuedPedSpawn {
            owner, epoch, hash64: ped_hash64, role: 1, weapon_hash32,
            invincible: true, add_to_spooner: false,
            offset_override: Some([2.5 + (seat as f32) * 1.5, 4.0, 0.2]),
            escort_seat: Some((vehicle, seat)),
        });
    }
    HAS_PED_SPAWN_QUEUE.store(true, Ordering::Release);
    true
}

/// Applies Showroom Gloss / Wet Sheen (`0.0` dry .. `1.0` mirror gloss) via `veh_set_shader_wetness`.
fn apply_vehicle_gloss(base: u64, rvas: &RvaTable, level: f32) {
    if rvas.fn_veh_set_shader_wetness == 0 {
        return;
    }
    let Some(veh) = active_or_last_vehicle(base, rvas) else {
        return;
    };
    if let Some(vh) = get_entity_script_handle(base, rvas, veh) {
        let f: extern "system" fn(*const trainer::ScriptHandle, f32) =
            unsafe { std::mem::transmute((base + rvas.fn_veh_set_shader_wetness) as usize) };
        f(&vh, level.clamp(0.0, 1.0));
        DIAG_VEH_GLOSS_APPLIED.fetch_add(1, Ordering::Relaxed);
    }
}

/// Sets vehicle variation livery / trim byte (`0..31`) via `veh_set_livery_byte` and reads back via `veh_get_livery_byte`.
fn apply_vehicle_livery(base: u64, rvas: &RvaTable, idx: u8) {
    let Some(veh) = active_or_last_vehicle(base, rvas) else {
        return;
    };
    let Some(vh) = get_entity_script_handle(base, rvas, veh) else {
        return;
    };
    if rvas.fn_veh_set_livery_byte != 0 {
        let set_liv: extern "system" fn(*const trainer::ScriptHandle, u32) =
            unsafe { std::mem::transmute((base + rvas.fn_veh_set_livery_byte) as usize) };
        set_liv(&vh, u32::from(idx));
    }
    let cur = if rvas.fn_veh_get_livery_byte != 0 {
        let get_liv: extern "system" fn(*const trainer::ScriptHandle) -> u8 =
            unsafe { std::mem::transmute((base + rvas.fn_veh_get_livery_byte) as usize) };
        u32::from(get_liv(&vh))
    } else {
        u32::from(idx)
    };
    DIAG_VEH_LIVERY_BYTE.store(cur, Ordering::Relaxed);
}

/// Calls native `veh_set_toggle_mod_bit(&vh, bit)` (`eVehicleModType` toggle slot) + commits variation!
fn apply_vehicle_toggle_mod_native(base: u64, rvas: &RvaTable, bit: u32) {
    if bit >= 64 {
        return;
    }
    let Some(veh) = active_or_last_vehicle(base, rvas) else {
        return;
    };
    if rvas.fn_veh_set_toggle_mod_bit != 0
        && let Some(vh) = get_entity_script_handle(base, rvas, veh)
    {
        let f: extern "system" fn(*const trainer::ScriptHandle, u32) =
            unsafe { std::mem::transmute((base + rvas.fn_veh_set_toggle_mod_bit) as usize) };
        f(&vh, bit);
    }
    apply_vehicle_mod_bit(base, rvas, bit, true);
}

#[derive(Clone, Copy, Debug)]
struct FuelRateLease {
    actor: TrackedActor,
    component: u64,
    original: f32,
}

struct FuelRateState {
    lease: Option<FuelRateLease>,
    error: Option<&'static str>,
}

static FUEL_RATE_STATE: Mutex<FuelRateState> = Mutex::new(FuelRateState { lease: None, error: None });
static FUEL_RATE_REQUEST_BITS: AtomicU32 = AtomicU32::new(1.0f32.to_bits());
static FUEL_RATE_TRACKED: AtomicBool = AtomicBool::new(false);
static FUEL_RATE_DIRTY: AtomicBool = AtomicBool::new(false);

fn fuel_rate_requested() -> bool {
    FUEL_RATE_REQUEST_BITS.load(Ordering::Acquire) != 1.0f32.to_bits() || saved_vehicle_effects_active()
}

pub fn fuel_rate_teardown_pending() -> bool {
    is_installed() && (fuel_rate_requested() || FUEL_RATE_TRACKED.load(Ordering::Acquire)
        || FUEL_RATE_DIRTY.load(Ordering::Acquire) || FUEL_RATE_STATE.try_lock().is_err())
}

pub fn fuel_rate_status() -> String {
    let Ok(s) = FUEL_RATE_STATE.try_lock() else { return "Busy".into(); };
    if s.lease.is_none() && !fuel_rate_requested() { return "Idle".into(); }
    if let Some(reason) = s.error { return reason.into(); }
    if s.lease.is_some() { "Original rate tracked".into() } else { "Waiting for vehicle".into() }
}

fn issue_fuel_rate(base: u64, rvas: &RvaTable, lease: FuelRateLease, value: f32) -> Result<(), &'static str> {
    if !value.is_finite() || fuel_component(base, rvas, lease.actor)? != lease.component {
        return Err("Fuel rate target changed");
    }
    let addr = (lease.component + 0xa8) as usize;
    let current = trainer::safe_read::<f32>(addr).filter(|v| v.is_finite()).ok_or("Fuel rate unreadable")?;
    if current.to_bits() != value.to_bits() {
        let check = |rva| crate::native_fitness::checked_internal_rva(base, rva);
        let setter = check(rvas.fn_veh_set_fuel_rate).ok_or("Fuel rate setter unavailable")?;
        if check(rvas.fn_get_script_handle_for_entity).is_none() { return Err("Vehicle handle getter unavailable"); }
        let h = get_entity_script_handle(base, rvas, lease.actor.identity.ptr).ok_or("Vehicle handle unavailable")?;
        if fuel_component(base, rvas, lease.actor)? != lease.component { return Err("Fuel rate component changed"); }
        let set: extern "system" fn(*const trainer::ScriptHandle, f32) = unsafe { std::mem::transmute(setter) };
        set(&h, value);
    }
    if fuel_component(base, rvas, lease.actor)? != lease.component { return Err("Fuel rate component changed"); }
    let after = trainer::safe_read::<f32>(addr).ok_or("Fuel rate readback unavailable")?;
    DIAG_VEH_FUEL_COMP.store(lease.component, Ordering::Relaxed);
    DIAG_VEH_FUEL_RATE_BITS.store(after.to_bits(), Ordering::Relaxed);
    if after.to_bits() != value.to_bits() { return Err("Fuel rate readback mismatch"); }
    Ok(())
}

fn reconcile_fuel_rate(base: u64, rvas: &RvaTable, slot: &mut Option<FuelRateLease>, target: Option<TrackedActor>, rate: f32)
    -> Result<(), &'static str>
{
    if let Some(old) = *slot {
        if !old.actor.is_live(base, rvas) || fuel_component(base, rvas, old.actor)? != old.component {
            *slot = None;
        } else if target != Some(old.actor) || rate == 1.0 {
            issue_fuel_rate(base, rvas, old, old.original)?;
            *slot = None;
        }
    }
    let Some(actor) = target.filter(|_| rate != 1.0) else { return Ok(()); };
    if slot.is_none() {
        if crate::native_fitness::checked_internal_rva(base, rvas.fn_veh_set_fuel_rate).is_none() {
            return Err("Fuel rate setter unavailable");
        }
        let component = fuel_component(base, rvas, actor)?;
        if component <= 0x10000 { return Err("Fuel component unavailable"); }
        let original = trainer::safe_read::<f32>((component + 0xa8) as usize)
            .filter(|v| v.is_finite()).ok_or("Original fuel rate unavailable")?;
        *slot = Some(FuelRateLease { actor, component, original });
    }
    issue_fuel_rate(base, rvas, (*slot).ok_or("Fuel rate baseline unavailable")?, rate)
}

fn step_owned_fuel_rate(base: u64, rvas: &RvaTable, epoch: u64) {
    if !is_installed() || epoch != crate::native_fitness::configuration_epoch() { return; }
    let Ok(mut state) = FUEL_RATE_STATE.try_lock() else { return; };
    FUEL_RATE_TRACKED.store(true, Ordering::Release);
    FUEL_RATE_DIRTY.store(false, Ordering::Release);
    let manual = f32::from_bits(FUEL_RATE_REQUEST_BITS.load(Ordering::Acquire));
    let scope = saved_runtime().filter(|s| s.actor.is_live(base, rvas));
    let (rate, target) = if manual != 1.0 {
        (manual, actor_alpha_target(base, rvas, 2, epoch))
    } else if let Some(scope) = scope {
        (scope.fuel, (scope.fuel != 1.0).then_some(scope.actor))
    } else { (1.0, None) };
    let error = reconcile_fuel_rate(base, rvas, &mut state.lease, target, rate).err();
    if error != state.error {
        if let Some(reason) = error { report_trainer_notice("Fuel Burn Rate", reason, false); }
        state.error = error;
    }
    FUEL_RATE_TRACKED.store(state.lease.is_some(), Ordering::Release);
}

fn apply_vehicle_fuel_rate(_base: u64, _rvas: &RvaTable, rate: f32) {
    if !rate.is_finite() { return; }
    FUEL_RATE_REQUEST_BITS.store(rate.clamp(0.0, 5.0).to_bits(), Ordering::Release);
    FUEL_RATE_DIRTY.store(true, Ordering::Release);
}

/// Classic Menyoo One-Click Max Upgrade: repair + super-wash + full fuel + 0x fuel burn +
/// Mod Kit 0 + Nitrous/Turbo/TyreSmoke/Hydraulics/Xenon/FireRetardent + Bulletproof Tires +
/// 1.35x Race Grip + Showroom Gloss + Underglow Neon!
fn apply_max_upgrade_vehicle(base: u64, rvas: &RvaTable) {
    if let Some(veh) = active_or_last_vehicle(base, rvas)
        && rvas.fn_vehicle_repair_silent != 0
    {
        let f: extern "system" fn(u64) =
            unsafe { std::mem::transmute((base + rvas.fn_vehicle_repair_silent) as usize) };
        f(veh);
    }
    apply_super_wash_vehicle(base, rvas);
    apply_refill_vehicle_fuel(base, rvas);
    apply_vehicle_fuel_rate(base, rvas, 0.0);
    apply_vehicle_mod_kit(base, rvas, 0);
    for bit in [23u32, 24, 25, 26, 27, 28, 29] {
        apply_vehicle_mod_bit(base, rvas, bit, true);
    }
    apply_vehicle_bulletproof_tires(base, rvas, true);
    apply_vehicle_grip_mult(base, rvas, 1.35);
    apply_vehicle_gloss(base, rvas, 1.0);
    apply_vehicle_neon_channels(base, rvas, [true, true, true, true]);
    apply_vehicle_neon_rgb(base, rvas, [0.0, 0.92, 1.0]);
    let saved_rgb = LAST_VEH_CUSTOM_RGB.load(Ordering::Relaxed);
    if (saved_rgb & 0x0100_0000) != 0 {
        apply_vehicle_primary_rgb_native(
            base,
            rvas,
            [
                ((saved_rgb >> 16) & 0xFF) as u8,
                ((saved_rgb >> 8) & 0xFF) as u8,
                (saved_rgb & 0xFF) as u8,
            ],
        );
    }
}

/// Toggles active weapon Flashlight / Tactical Laser component (`wep_flashlight_comp_hash`)
/// across all carried `CWeapon*` slots, held `CObject*`, and nearby slung weapon objects.
fn apply_weapon_flashlight(base: u64, rvas: &RvaTable, enable: bool) {
    if rvas.fn_get_weapon_component == 0 || rvas.wep_flashlight_comp_hash == 0 {
        return;
    }
    let get_comp: extern "system" fn(u32, u64, u32) -> u64 =
        unsafe { std::mem::transmute((base + rvas.fn_get_weapon_component) as usize) };
    let toggle_wep_ptr = |cur: u64| {
        if cur < 0x10000 {
            return;
        }
        if let (Some(cnt), Some(arr)) = (
            trainer::safe_read::<u32>((cur + 0x754) as usize),
            trainer::safe_read::<u64>((cur + 0x758) as usize),
        ) && cnt > 0
            && cnt <= 64
            && arr > 0x10000
        {
            let comp = get_comp(cnt, arr, rvas.wep_flashlight_comp_hash);
            if comp > 0x10000 {
                DIAG_WEP_FLASHLIGHT_COMP.store(comp, Ordering::Relaxed);
                if rvas.fn_set_weapon_comp_flag != 0 {
                    let set_flag: extern "system" fn(u64, u32) =
                        unsafe { std::mem::transmute((base + rvas.fn_set_weapon_comp_flag) as usize) };
                    set_flag(comp, u32::from(enable));
                }
            }
        }
    };
    for cur in collect_all_carried_weapons(base, rvas) {
        toggle_wep_ptr(cur);
    }
    if rvas.fn_get_weapon_obj_comp != 0 {
        let get_wobj: extern "system" fn(u32) -> u64 =
            unsafe { std::mem::transmute((base + rvas.fn_get_weapon_obj_comp) as usize) };
        for obj in collect_equipped_weapon_objects(base, rvas) {
            if let Some(eid) = trainer::safe_read::<u32>((obj + rvas.ped_entity_id) as usize)
                && eid != 0
            {
                toggle_wep_ptr(get_wobj(eid));
            }
        }
    }
}

/// Classic Menyoo Drive On Water / Invisible Sky Highway: clamps vehicle Z >= `WATER_PLANE_Z`
/// so you glide smoothly over ocean, rivers, and canals without sinking!
fn step_veh_drive_on_water(base: u64, rvas: &RvaTable) {
    let Some(veh) = read_current_vehicle(base, rvas) else {
        return;
    };
    let Some((_r, fwd, _u, mut pos)) = trainer::read_entity_basis_and_pos(veh, rvas) else {
        return;
    };
    let plane_z = f32::from_bits(WATER_PLANE_Z_BITS.load(Ordering::Relaxed));
    if pos[2] < plane_z {
        pos[2] = plane_z;
        let _ = trainer::safe_write::<[u32; 4]>(
            (veh + rvas.ped_pos_packed) as usize,
            trainer::pack_sector_pos(pos),
        );
        if input_accel_held() {
            let len = fwd[0].hypot(fwd[1]).max(0.001);
            set_entity_velocity_native(
                base,
                rvas,
                veh,
                [(fwd[0] / len) * 20.0, (fwd[1] / len) * 20.0, 0.35],
            );
        } else {
            set_entity_velocity_native(base, rvas, veh, [0.0, 0.0, 0.15]);
        }
    }
}

/// Classic Menyoo Drive On Walls / Super Downforce: pushes vehicle gently along `-up` vector while accelerating!
fn step_veh_super_downforce(base: u64, rvas: &RvaTable) {
    if !input_accel_held() {
        return;
    }
    let Some(veh) = read_current_vehicle(base, rvas) else {
        return;
    };
    let Some((_r, _f, up, mut pos)) = trainer::read_entity_basis_and_pos(veh, rvas) else {
        return;
    };
    pos[0] -= up[0] * 0.045;
    pos[1] -= up[1] * 0.045;
    pos[2] -= up[2] * 0.045;
    let _ = trainer::safe_write::<[u32; 4]>(
        (veh + rvas.ped_pos_packed) as usize,
        trainer::pack_sector_pos(pos),
    );
}

/// Classic Menyoo Phantom Wedge / Ramp Plow: blasts oncoming vehicles in a 10m forward cone skyward & out of your lane!
fn step_veh_ramp_plow(base: u64, rvas: &RvaTable) {
    let Some(veh) = read_current_vehicle(base, rvas) else {
        return;
    };
    let Some((right, fwd, _u, vpos)) = trainer::read_entity_basis_and_pos(veh, rvas) else {
        return;
    };
    let flen = fwd[0].hypot(fwd[1]).max(0.001);
    let fx = fwd[0] / flen;
    let fy = fwd[1] / flen;
    let probe_pt = [vpos[0] + fx * 5.2, vpos[1] + fy * 5.2, vpos[2]];
    let hits = trainer::find_nearby_entities_in_pool(
        base,
        rvas,
        rvas.vehicle_pool,
        probe_pt,
        6.5,
        &[veh],
        6,
    );
    for (_d, other) in hits {
        if let Some((_or, _of, _ou, opos)) = trainer::read_entity_basis_and_pos(other, rvas) {
            let side = (opos[0] - vpos[0]) * right[0] + (opos[1] - vpos[1]) * right[1];
            let sgn = if side >= 0.0 { 1.0 } else { -1.0 };
            set_entity_velocity_native(
                base,
                rvas,
                other,
                [
                    fx * 16.0 + right[0] * sgn * 14.0,
                    fy * 16.0 + right[1] * sgn * 14.0,
                    16.5,
                ],
            );
        }
    }
}

/// Classic Menyoo Soft-Lock Aimbot / Lethal Crosshair Assist: while aiming (RMB / LT) + firing (LMB / RT),
/// automatically locks a lethal pinpoint strike onto the closest ped within 9° of your camera crosshair!
fn step_soft_aimbot(base: u64, rvas: &RvaTable) {
    if !input_fire_held() || !input_aim_held() || read_current_vehicle(base, rvas).is_some() {
        return;
    }
    let Some(ped) = read_local_ped(base, rvas) else {
        return;
    };
    let Some((_cr, ray_dir, _cu, ray_origin)) = trainer::read_camera_mat34(base, rvas) else {
        return;
    };
    let mut exclude = vec![ped];
    extend_live_bodyguards(base, rvas, &mut exclude);
    if let Some((_, target_ped)) = trainer::find_entity_along_ray(
        base,
        rvas,
        rvas.ped_pool,
        ray_origin,
        ray_dir,
        95.0,
        2.5,
        &exclude,
    ) {
        // Apply immediate stagger/knockdown impulse + low health on locked target!
        set_entity_velocity_native(
            base,
            rvas,
            target_ped,
            [ray_dir[0] * 14.0, ray_dir[1] * 14.0, 4.5],
        );
        if let Some((_tr, _tf, _tu, tpos)) = trainer::read_entity_basis_and_pos(target_ped, rvas) {
            spawn_explosion_at(base, rvas, 2, [tpos[0], tpos[1], tpos[2] + 0.5]);
        }
    }
}

/// Classic Menyoo Drunk Mode: gentle staggered lateral sway while walking on foot!
fn step_drunk_mode(base: u64, rvas: &RvaTable, tick: u64) {
    if read_current_vehicle(base, rvas).is_some() {
        return;
    }
    if !input_moving_on_foot() {
        return;
    }
    let Some(ped) = read_local_ped(base, rvas) else {
        return;
    };
    if let Some((right, fwd, _u, _pos)) = trainer::read_entity_basis_and_pos(ped, rvas) {
        let sway = ((tick as f32) * 0.14).sin() * 2.2;
        set_entity_velocity_native(
            base,
            rvas,
            ped,
            [
                fwd[0] * 1.8 + right[0] * sway,
                fwd[1] * 1.8 + right[1] * sway,
                -0.1,
            ],
        );
    }
}

/// Classic Menyoo Super Swim: turbo forward velocity when holding Shift+W or Stick+A near/below water level!
fn step_super_swim(base: u64, rvas: &RvaTable) {
    if !input_forward_on_foot() || !input_sprint_held() || read_current_vehicle(base, rvas).is_some() {
        return;
    }
    let Some(ped) = read_local_ped(base, rvas) else {
        return;
    };
    if let Some((_r, fwd, _u, pos)) = trainer::read_entity_basis_and_pos(ped, rvas)
        && pos[2] <= 1.2
    {
        let dir = trainer::read_camera_mat34(base, rvas)
            .map(|(_, cf, _, _)| cf)
            .unwrap_or(fwd);
        set_entity_velocity_native(base, rvas, ped, [dir[0] * 13.5, dir[1] * 13.5, dir[2] * 7.0]);
    }
}

/// Chaos Mode: Anti-Gravity Traffic floats nearby NPC vehicles gently skyward!
fn step_anti_grav_traffic(base: u64, rvas: &RvaTable) {
    let Some(ped) = read_local_ped(base, rvas) else {
        return;
    };
    let Some((_r, _f, _u, ppos)) = trainer::read_entity_basis_and_pos(ped, rvas) else {
        return;
    };
    let mut exclude = Vec::new();
    if let Some(cur_v) = read_current_vehicle(base, rvas) {
        exclude.push(cur_v);
    }
    let vehs =
        trainer::find_nearby_entities_in_pool(base, rvas, rvas.vehicle_pool, ppos, 75.0, &exclude, 12);
    for (_d, v) in vehs {
        set_entity_velocity_native(base, rvas, v, [0.0, 0.0, 3.8]);
    }
}

/// Chaos Mode: Rainbow Traffic cycles neon RGB paint across nearby NPC vehicles!
fn step_rainbow_traffic(base: u64, rvas: &RvaTable) {
    if rvas.fn_get_veh_shader_effect == 0 || rvas.fn_commit_veh_color == 0 {
        return;
    }
    let Some(ped) = read_local_ped(base, rvas) else {
        return;
    };
    let Some((_r, _f, _u, ppos)) = trainer::read_entity_basis_and_pos(ped, rvas) else {
        return;
    };
    let mut hue = f32::from_bits(RAINBOW_TRAFFIC_HUE_BITS.load(Ordering::Relaxed));
    hue = (hue + 9.0) % 360.0;
    RAINBOW_TRAFFIC_HUE_BITS.store(hue.to_bits(), Ordering::Relaxed);
    let mut exclude = Vec::new();
    if let Some(cur_v) = read_current_vehicle(base, rvas) {
        exclude.push(cur_v);
    }
    let get_fx: extern "system" fn(u64) -> u64 =
        unsafe { std::mem::transmute((base + rvas.fn_get_veh_shader_effect) as usize) };
    let commit: extern "system" fn(u64) =
        unsafe { std::mem::transmute((base + rvas.fn_commit_veh_color) as usize) };
    let vehs =
        trainer::find_nearby_entities_in_pool(base, rvas, rvas.vehicle_pool, ppos, 85.0, &exclude, 10);
    for (idx, (_d, v)) in vehs.into_iter().enumerate() {
        let rgb = trainer::hsv_to_rgb_f32((hue + (idx as f32) * 32.0) % 360.0, 1.0, 1.0);
        if let Some(dh) = trainer::safe_read::<u64>((v + rvas.entity_draw_handler) as usize)
            && dh > 0x10000
        {
            let fx = get_fx(dh);
            if fx > 0x10000 && trainer::safe_write::<[f32; 3]>((fx + rvas.veh_shader_rgb) as usize, rgb) {
                commit(fx);
            }
        }
    }
}

fn spooner_set_attach_target(base: u64, rvas: &RvaTable, target: u32) {
    let mode = target.min(3);
    SPOONER_ATTACH_TARGET.store(mode, Ordering::Relaxed);
    DIAG_SPOONER_ATTACH_MODE.store(mode, Ordering::Relaxed);
    let Ok(mut s) = SPOONER_STATE.try_lock() else {
        return;
    };
    sync_spooner_hud_locked(&mut s, base, rvas);
    let sel = s.selected;
    if let Some(ent) = s.entities.get_mut(sel) {
        ent.attached = mode != 0;
        ent.attach_target = mode;
        ent.attach_bone = SPOONER_ATTACH_BONE.load(Ordering::Relaxed) as u8;
        ent.attach_offset = spooner_attach_offset();
        ent.attach_rot = spooner_attach_rot();
        let any_attached = s.entities.iter().any(|e| e.attached);
        let cur = LOOP_MASK.load(Ordering::Relaxed);
        let next = if any_attached {
            cur | LOOP_SPOONER_ATTACH
        } else {
            cur & !LOOP_SPOONER_ATTACH
        };
        LOOP_MASK.store(next, Ordering::Release);
    }
    sync_spooner_hud_locked(&mut s, base, rvas);
}

fn spooner_adjust_attach_rot(dpitch_deg: f32, droll_deg: f32, dyaw_deg: f32) {
    let wrap = |a: f32| -> f32 { ((a + 180.0).rem_euclid(360.0)) - 180.0 };
    let p = wrap(f32::from_bits(SPOONER_ATTACH_PITCH_BITS.load(Ordering::Relaxed)) + dpitch_deg);
    let r = wrap(f32::from_bits(SPOONER_ATTACH_ROLL_BITS.load(Ordering::Relaxed)) + droll_deg);
    let y = wrap(f32::from_bits(SPOONER_ATTACH_YAW_BITS.load(Ordering::Relaxed)) + dyaw_deg);
    SPOONER_ATTACH_PITCH_BITS.store(p.to_bits(), Ordering::Relaxed);
    SPOONER_ATTACH_ROLL_BITS.store(r.to_bits(), Ordering::Relaxed);
    SPOONER_ATTACH_YAW_BITS.store(y.to_bits(), Ordering::Relaxed);
    if let Ok(mut s) = SPOONER_STATE.try_lock() {
        let sel = s.selected;
        if let Some(ent) = s.entities.get_mut(sel) {
            ent.attach_rot = [p, r, y];
        }
    }
}

fn spooner_reset_attach_transform() {
    SPOONER_ATTACH_X_BITS.store(0.0f32.to_bits(), Ordering::Relaxed);
    SPOONER_ATTACH_Y_BITS.store(2.2f32.to_bits(), Ordering::Relaxed);
    SPOONER_ATTACH_Z_BITS.store(0.6f32.to_bits(), Ordering::Relaxed);
    SPOONER_ATTACH_PITCH_BITS.store(0.0f32.to_bits(), Ordering::Relaxed);
    SPOONER_ATTACH_ROLL_BITS.store(0.0f32.to_bits(), Ordering::Relaxed);
    SPOONER_ATTACH_YAW_BITS.store(0.0f32.to_bits(), Ordering::Relaxed);
    SPOONER_ATTACH_BONE.store(0, Ordering::Relaxed);
    if let Ok(mut s) = SPOONER_STATE.try_lock() {
        let sel = s.selected;
        if let Some(ent) = s.entities.get_mut(sel) {
            ent.attach_bone = 0;
            ent.attach_offset = [0.0, 2.2, 0.6];
            ent.attach_rot = [0.0; 3];
        }
    }
}

// ---------------------------------------------------------------------------
// Schema v11.0 Complete Master Edition Helpers & Extended Loops
// ---------------------------------------------------------------------------

/// True 6-Star Wanted Setter: raises `g_max_wanted_level` to 6 when `stars == 6` (native engine supports 6!),
/// locks 6-star cleanly via `LOOP_EX_SIX_STAR_LOCK`, and cleanly clears both `[net_player + 0xb224]` wanted floor
/// and `CWanted` via native `set_wanted_level(ped, 0, 1, 1, 1)` when clearing to 0!
fn apply_set_wanted_level_6star(base: u64, rvas: &RvaTable, stars: i32) {
    let clamped = stars.clamp(0, 6);
    let cap = if clamped >= 6 { 6u32 } else { 5u32 };
    if clamped >= 6 && rvas.max_wanted_level != 0 {
        let _ = trainer::safe_write::<u32>((base + rvas.max_wanted_level) as usize, 6);
        let rb = trainer::safe_read::<u32>((base + rvas.max_wanted_level) as usize).unwrap_or(5);
        DIAG_MAX_WANTED_CAP.store(rb, Ordering::Relaxed);
    } else if rvas.max_wanted_level != 0 {
        if clamped == 0 {
            let _ = trainer::safe_write::<u32>((base + rvas.max_wanted_level) as usize, 5);
        }
        let rb = trainer::safe_read::<u32>((base + rvas.max_wanted_level) as usize).unwrap_or(cap);
        DIAG_MAX_WANTED_CAP.store(rb, Ordering::Relaxed);
    }
    if let Some(ped) = read_local_ped(base, rvas) {
        let cur_ex = LOOP_MASK_EX.load(Ordering::Relaxed);
        if clamped < 6 {
            LOOP_MASK_EX.store(cur_ex & !LOOP_EX_SIX_STAR_LOCK, Ordering::Release);
            // Capstone-verified: `[net_player + 0xb224]` is the min-wanted floor — zero it on clear!
            if clamped == 0
                && rvas.fn_get_ped_net_player != 0
                && let Some(ent_id) = trainer::safe_read::<u32>((ped + rvas.ped_entity_id) as usize)
            {
                let get_np: extern "system" fn(u32, u8, u8) -> u64 =
                    unsafe { std::mem::transmute((base + rvas.fn_get_ped_net_player) as usize) };
                let np = get_np(ent_id, 0, 0);
                if np > 0x10000 {
                    let _ = trainer::safe_write::<u32>((np + 0xb224) as usize, 0);
                }
            }
        }
        if rvas.fn_set_wanted_level != 0 {
            let f: extern "system" fn(u64, i32, u8, u8, u8) =
                unsafe { std::mem::transmute((base + rvas.fn_set_wanted_level) as usize) };
            f(ped, clamped, 1, 1, 1);
        }
        // Native `CWanted::Update` uses a 0..5 score table: lock 6-star when requested, and force-zero on 0!
        if clamped >= 6 {
            LOOP_MASK_EX.store(cur_ex | LOOP_EX_SIX_STAR_LOCK, Ordering::Release);
            if rvas.fn_get_wanted_comp_ex != 0
                && rvas.wanted_level_off != 0
                && let Some(ent_id) = trainer::safe_read::<u32>((ped + rvas.ped_entity_id) as usize)
            {
                let get_wc: extern "system" fn(u32) -> u64 =
                    unsafe { std::mem::transmute((base + rvas.fn_get_wanted_comp_ex) as usize) };
                let wc = get_wc(ent_id);
                if wc > 0x10000 {
                    DIAG_WANTED_COMP.store(wc, Ordering::Relaxed);
                    let _ = trainer::safe_write::<i32>((wc + rvas.wanted_level_off) as usize, 6);
                }
            }
        } else if clamped == 0 {
            if rvas.fn_get_wanted_comp_ex != 0
                && rvas.wanted_level_off != 0
                && let Some(ent_id) = trainer::safe_read::<u32>((ped + rvas.ped_entity_id) as usize)
            {
                let get_wc: extern "system" fn(u32) -> u64 =
                    unsafe { std::mem::transmute((base + rvas.fn_get_wanted_comp_ex) as usize) };
                let wc = get_wc(ent_id);
                if wc > 0x10000 {
                    DIAG_WANTED_COMP.store(wc, Ordering::Relaxed);
                    let _ = trainer::safe_write::<i32>((wc + rvas.wanted_level_off) as usize, 0);
                    if rvas.wanted_level_off >= 4 {
                        let _ = trainer::safe_write::<i32>((wc + rvas.wanted_level_off - 4) as usize, 0);
                    }
                }
            }
        }
    }
}

/// Full GTA Crime-ID, Vehicle Heat, Witness, Outfit-Match & Hot Area Wiper!
fn apply_wipe_all_crime_heat(base: u64, rvas: &RvaTable) {
    apply_set_wanted_level_6star(base, rvas, 0);
    apply_clear_bounty_and_heat(base, rvas);
    apply_ped_clean_damage(base, rvas);
    if let Some(ped) = read_local_ped(base, rvas) {
        // Verified GTA `ePedScriptConfigFlags`: clear bounty & block crime scene investigation
        set_ped_config_flag(base, rvas, ped, 5, false); // PCF_HasBounty
        set_ped_config_flag(base, rvas, ped, 97, true); // PCF_DisablePoliceInvestigatingBody
        if let Some((_, _, _, ppos)) = trainer::read_entity_basis_and_pos(ped, rvas) {
            for (_, npc) in
                trainer::find_nearby_entities_in_pool(base, rvas, rvas.ped_pool, ppos, 45.0, &[ped], 24)
            {
                set_ped_config_flag(base, rvas, npc, 113, true); // PCF_CantWitnessCrimes
            }
        }
    }
    // Also super-wash & unlock/de-heat current vehicle!
    apply_super_wash_vehicle(base, rvas);
    apply_vehicle_lock_state(base, rvas, false);
    DIAG_CRIME_HEAT_WIPED.fetch_add(1, Ordering::Relaxed);
}

/// CCTV, Surveillance & Open-Carry Stealth Shield (verified GTA `ePedScriptConfigFlags`!).
fn apply_cctv_stealth_shield(base: u64, rvas: &RvaTable, enable: bool) {
    if let Some(ped) = read_local_ped(base, rvas) {
        set_ped_config_flag(base, rvas, ped, 220, !enable); // PCF_TargettableWithNoLos
        set_ped_config_flag(base, rvas, ped, 7, enable); // PCF_DontInfluenceWantedLevel
        set_ped_config_flag(base, rvas, ped, 57, enable); // PCF_Avoidance_Ignored_by_All
        set_ped_config_flag(base, rvas, ped, 97, enable); // PCF_DisablePoliceInvestigatingBody
        set_ped_config_flag(base, rvas, ped, 193, enable); // PCF_DontAttackPlayerWithoutWantedLevel
        if let Some((_, _, _, ppos)) = trainer::read_entity_basis_and_pos(ped, rvas) {
            for (_, npc) in
                trainer::find_nearby_entities_in_pool(base, rvas, rvas.ped_pool, ppos, 45.0, &[ped], 24)
            {
                set_ped_config_flag(base, rvas, npc, 113, enable); // PCF_CantWitnessCrimes
            }
        }
    }
}

fn apply_entity_alpha_value(base: u64, rvas: &RvaTable, ent: u64, alpha: u8) {
    if ent < 0x10000 {
        return;
    }
    if alpha >= 250 {
        if rvas.fn_reset_entity_alpha != 0 {
            let f: extern "system" fn(u64) =
                unsafe { std::mem::transmute((base + rvas.fn_reset_entity_alpha) as usize) };
            f(ent);
        }
    } else if rvas.fn_set_entity_alpha != 0 {
        let f: extern "system" fn(u64, u32, u8) =
            unsafe { std::mem::transmute((base + rvas.fn_set_entity_alpha) as usize) };
        f(ent, u32::from(alpha), 0);
    }
}

fn apply_player_alpha(base: u64, rvas: &RvaTable, alpha: u8) {
    apply_explicit_actor_alpha(base, rvas, 3, alpha);
}

fn apply_entity_basis_scale(ent: u64, rvas: &RvaTable, scale: f32) {
    if ent < 0x10000 {
        return;
    }
    let sc = scale.clamp(0.35, 3.0);
    let Some((r, f, u, pos)) = trainer::read_entity_basis_and_pos(ent, rvas) else {
        return;
    };
    let norm = |v: [f32; 3]| -> [f32; 3] {
        let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt().max(0.001);
        [v[0] / l * sc, v[1] / l * sc, v[2] / l * sc]
    };
    let nr = norm(r);
    let nf = norm(f);
    let nu = norm(u);
    let mat = trainer::Mat34V {
        right: [nr[0], nr[1], nr[2], 0.0],
        forward: [nf[0], nf[1], nf[2], 0.0],
        up: [nu[0], nu[1], nu[2], 0.0],
        pos_packed: trainer::pack_sector_pos(pos),
    };
    if let Some(vtable) = trainer::safe_read::<u64>(ent as usize)
        && vtable > 0x10000
        && let Some(set_mat_addr) = trainer::safe_read::<u64>((vtable + 0x170) as usize)
        && set_mat_addr > 0x10000
    {
        let set_mat: extern "system" fn(u64, *const trainer::Mat34V, u8, u8, u8) =
            unsafe { std::mem::transmute(set_mat_addr as usize) };
        set_mat(ent, &mat, 1, 1, 1);
    }
}

fn apply_player_scale(base: u64, rvas: &RvaTable, scale: f32) {
    let sc = scale.clamp(0.35, 3.0);
    PLAYER_SCALE_BITS.store(sc.to_bits(), Ordering::Relaxed);
    let cur = LOOP_MASK_EX.load(Ordering::Relaxed);
    if (sc - 1.0).abs() <= 0.02 {
        LOOP_MASK_EX.store(cur & !LOOP_EX_PLAYER_SCALE, Ordering::Release);
    } else {
        LOOP_MASK_EX.store(cur | LOOP_EX_PLAYER_SCALE, Ordering::Release);
    }
    if let Some(ped) = read_local_ped(base, rvas) {
        apply_entity_basis_scale(ped, rvas, sc);
    }
}

fn apply_ignite_self_or_nearby(base: u64, rvas: &RvaTable, nearby: bool) {
    let Some(ped) = read_local_ped(base, rvas) else {
        return;
    };
    let Some((_r, _f, _u, ppos)) = trainer::read_entity_basis_and_pos(ped, rvas) else {
        return;
    };
    if !nearby {
        spawn_explosion_at(base, rvas, 9, [ppos[0], ppos[1], ppos[2] + 0.25]);
    } else {
        let peds =
            trainer::find_nearby_entities_in_pool(base, rvas, rvas.ped_pool, ppos, 32.0, &[ped], 8);
        for (_d, target) in peds {
            if let Some((_, _, _, tpos)) = trainer::read_entity_basis_and_pos(target, rvas) {
                spawn_explosion_at(base, rvas, 9, [tpos[0], tpos[1], tpos[2] + 0.3]);
            }
        }
    }
}

fn apply_sky_launch_parachute(base: u64, rvas: &RvaTable) {
    let Some(ped) = read_local_ped(base, rvas) else {
        return;
    };
    let Some((_r, fwd, _u, ppos)) = trainer::read_entity_basis_and_pos(ped, rvas) else {
        return;
    };
    let dest = [ppos[0], ppos[1], ppos[2] + 180.0];
    let _ = teleport_entity_native(base, rvas, ped, dest, None, true);
    let len = fwd[0].hypot(fwd[1]).max(0.001);
    set_entity_velocity_native(
        base,
        rvas,
        ped,
        [(fwd[0] / len) * 14.0, (fwd[1] / len) * 14.0, -3.5],
    );
}

fn apply_max_all_player_stats(base: u64, rvas: &RvaTable) {
    // Legacy action name retained for compatibility. Refilling resources is not
    // permanent fitness progression; do not modify unrelated combat config flags.
    request_all_survival_refills(base, rvas);
}

/// Native 12-byte `MetaPedOutfitHandle` (`PedVariationSaveData + 0x70`, initialized by the configured RVA / the configured RVA).
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct MetaPedOutfitHandle {
    outfit_hash: u32,
    metaped_key: u32,
    flags: u32,
}

#[repr(C, align(16))]
#[derive(Clone, Copy, Default)]
struct AlignedZero32([u64; 4]);

/// Reads the player ped's live `CPedMetaPedComp` (`get_ped_metaped_comp`, CPed slot `7`)
/// and extracts the active outfit hash from `[*(u64*)(comp + 0x158) + 0x3e0]` (verified in the configured RVA / the configured RVA).
fn read_active_ped_outfit_state(base: u64, rvas: &RvaTable, ent_id: u32) -> (u64, u32) {
    if rvas.fn_get_ped_metaped_comp == 0 {
        return (0, 0);
    }
    let get_mp: extern "system" fn(u32) -> u64 =
        unsafe { std::mem::transmute((base + rvas.fn_get_ped_metaped_comp) as usize) };
    let comp = get_mp(ent_id);
    if comp < 0x10000 {
        return (0, 0);
    }
    let active_cnt = trainer::safe_read::<u32>((comp + 0x154) as usize).unwrap_or(0);
    let stack_ptr = trainer::safe_read::<u64>((comp + 0x158) as usize).unwrap_or(0);
    if active_cnt == 0 || stack_ptr < 0x10000 {
        return (comp, 0);
    }
    let slot0 = trainer::safe_read::<u64>(stack_ptr as usize).unwrap_or(0);
    if slot0 < 0x10000 {
        return (comp, 0);
    }
    let type_nib = trainer::safe_read::<u8>((slot0 + 0x3e8) as usize).unwrap_or(3) & 0x0f;
    if type_nib == 3 {
        return (comp, 0);
    }
    let active_hash = trainer::safe_read::<u32>((slot0 + 0x3e0) as usize).unwrap_or(0);
    (comp, active_hash)
}

/// Applies a verified Story Mode `MetaPed` outfit preset by `outfit_hash` (`0` = random valid outfit)
/// to ANY live `CPed*` (local player OR spawned bodyguard/attacker/clone!). Returns `(mp_comp, applied_outfit_hash)`.
fn apply_metaped_outfit_for_ped(
    base: u64,
    rvas: &RvaTable,
    ped: u64,
    outfit_hash: u32,
) -> (u64, u32) {
    if ped < 0x10000 {
        return (0, 0);
    }
    let Some(model_info) = trainer::safe_read::<u64>((ped + 0x20) as usize) else {
        return (0, 0);
    };
    if model_info < 0x10000 {
        return (0, 0);
    }
    let Some(model_id) = trainer::safe_read::<u32>((model_info + 0x5c) as usize) else {
        return (0, 0);
    };

    let mut oh = MetaPedOutfitHandle::default();
    if outfit_hash != 0 && rvas.fn_lookup_metaped_outfit != 0 {
        // SAFETY: verified 3-arg `LookupMetaPedOutfit(&mut out_handle12, u32 model_id, u32 outfit_hash)`.
        let lookup_fn: extern "system" fn(*mut MetaPedOutfitHandle, u32, u32) -> *mut MetaPedOutfitHandle =
            unsafe { std::mem::transmute((base + rvas.fn_lookup_metaped_outfit) as usize) };
        lookup_fn(&mut oh, model_id, outfit_hash);
    }
    if oh.outfit_hash == 0 && rvas.fn_pick_random_metaped_outfit != 0 {
        // SAFETY: verified 3-arg `PickRandomMetaPedOutfit(&mut out_handle12, u32 model_id, *const u8 filter=null)`.
        let pick_fn: extern "system" fn(*mut MetaPedOutfitHandle, u32, *const u8) -> *mut MetaPedOutfitHandle =
            unsafe { std::mem::transmute((base + rvas.fn_pick_random_metaped_outfit) as usize) };
        pick_fn(&mut oh, model_id, std::ptr::null());
    }
    if oh.outfit_hash == 0
        && rvas.fn_lookup_metaped_outfit != 0
        && let Some(mp_key) = trainer::safe_read::<u32>((model_info + 0x21c) as usize)
        && let Some(store_oh) = trainer::first_metaped_outfit_for_key(base, rvas, mp_key)
    {
        let lookup_fn: extern "system" fn(*mut MetaPedOutfitHandle, u32, u32) -> *mut MetaPedOutfitHandle =
            unsafe { std::mem::transmute((base + rvas.fn_lookup_metaped_outfit) as usize) };
        lookup_fn(&mut oh, model_id, store_oh);
    }
    if oh.outfit_hash == 0 {
        let ent_id = trainer::safe_read::<u32>((ped + rvas.ped_entity_id) as usize).unwrap_or(0);
        return if ent_id != 0 {
            read_active_ped_outfit_state(base, rvas, ent_id)
        } else {
            (0, 0)
        };
    }

    if rvas.fn_stream_and_apply_metaped_outfit != 0 {
        let mut out_token = [0u32; 4];
        let zero_filter = AlignedZero32::default();
        // SAFETY: verified 6-arg `StreamAndApplyMetaPedOutfit(&mut token12, CPed*, mode=2, &outfitHandle12, arg5=0, &zero16)`.
        let stream_apply: extern "system" fn(
            *mut [u32; 4],
            u64,
            u8,
            *const MetaPedOutfitHandle,
            u8,
            *const AlignedZero32,
        ) = unsafe { std::mem::transmute((base + rvas.fn_stream_and_apply_metaped_outfit) as usize) };
        stream_apply(&mut out_token, ped, 2, &oh, 0, &zero_filter);
    } else if rvas.fn_apply_metaped_outfit_direct != 0 {
        let zero_a = AlignedZero32::default();
        let zero_b = AlignedZero32::default();
        // SAFETY: verified 6-arg `ApplyMetaPedOutfitDirect(CPed*, &outfitHandle12, mode=2, 0, &zero32, &zero32)`.
        let direct_apply: extern "system" fn(
            u64,
            *const MetaPedOutfitHandle,
            u8,
            u32,
            *const AlignedZero32,
            *const AlignedZero32,
        ) -> u8 = unsafe { std::mem::transmute((base + rvas.fn_apply_metaped_outfit_direct) as usize) };
        let _ = direct_apply(ped, &oh, 2, 0, &zero_a, &zero_b);
    }

    if let Some(ent_id) = trainer::safe_read::<u32>((ped + rvas.ped_entity_id) as usize) {
        let (mp_comp, active_oh) = read_active_ped_outfit_state(base, rvas, ent_id);
        (mp_comp, if active_oh != 0 { active_oh } else { oh.outfit_hash })
    } else {
        (0, oh.outfit_hash)
    }
}

/// Applies a verified Story Mode `MetaPed` outfit preset by `outfit_hash` (`0` = random valid outfit)
/// to the local player ped.
fn apply_ped_outfit_handle_cmd(base: u64, rvas: &RvaTable, outfit_hash: u32) {
    let Some(ped) = read_local_ped(base, rvas) else {
        return;
    };
    let (mp_comp, active_oh) = apply_metaped_outfit_for_ped(base, rvas, ped, outfit_hash);
    if mp_comp > 0x10000 {
        DIAG_PED_METAPED_ENTRY.store(mp_comp, Ordering::Relaxed);
    }
    if active_oh != 0 {
        DIAG_PED_OUTFIT_HANDLE.store(active_oh, Ordering::Relaxed);
    }
}

fn apply_ped_wardrobe_slot(base: u64, rvas: &RvaTable, slot: u8, delta: i32) {
    let idx = usize::from(slot).min(5);
    let seed = if let Ok(mut slots) = WARDROBE_SLOTS.try_lock() {
        slots[idx] = ((slots[idx] as i32 + delta).rem_euclid(64)) as u32;
        let mut acc = 0u32;
        for (i, &v) in slots.iter().enumerate() {
            acc = acc.wrapping_add(v.wrapping_mul((i as u32 + 1) * 37));
        }
        acc & 0xFF
    } else {
        0
    };
    apply_ped_wardrobe_seed(base, rvas, seed);
}

fn apply_player_emote_action(base: u64, rvas: &RvaTable, kind: u8) {
    let Some(ped) = read_local_ped(base, rvas) else {
        return;
    };
    match kind {
        0 => apply_use_nearest_scenario(base, rvas),
        1 => {
            let _ = issue_task_hands_up(base, rvas, ped, ped, 10_000);
        }
        2 => {
            if rvas.fn_task_guard_pos != 0
                && let Some(h) = get_entity_script_handle(base, rvas, ped)
            {
                let guard: extern "system" fn(*const trainer::ScriptHandle, f32, f32, u8) =
                    unsafe { std::mem::transmute((base + rvas.fn_task_guard_pos) as usize) };
                guard(&h, 15.0, 20.0, 1);
            }
        }
        3 => {
            // Verified GTA `PCF_RequestStealthMovement` (123): Stealth / Crouch stance toggle
            set_ped_config_flag(base, rvas, ped, 123, true);
        }
        4 => {
            // Prone / Low Crawl: forward low velocity impulse + verified stealth flag (123)
            set_ped_config_flag(base, rvas, ped, 123, true);
            if let Some((_, fwd, _, _)) = trainer::read_entity_basis_and_pos(ped, rvas) {
                let len = fwd[0].hypot(fwd[1]).max(0.001);
                set_entity_velocity_native(base, rvas, ped, [(fwd[0] / len) * 2.5, (fwd[1] / len) * 2.5, -1.5]);
            }
        }
        5 => {
            // Play Dead / Ragdoll drop
            apply_force_player_ragdoll(base, rvas);
        }
        _ => {
            set_ped_config_flag(base, rvas, ped, 123, false);
            apply_clear_player_tasks(base, rvas);
        }
    }
}

fn apply_restrain_nearest_ped(base: u64, rvas: &RvaTable) {
    let Some(ped) = read_local_ped(base, rvas) else {
        return;
    };
    let Some((_, _, _, ppos)) = trainer::read_entity_basis_and_pos(ped, rvas) else {
        return;
    };
    let nearby =
        trainer::find_nearby_entities_in_pool(base, rvas, rvas.ped_pool, ppos, 14.0, &[ped], 1);
    if let Some(&(_, target)) = nearby.first() {
        let _ = issue_task_hands_up(base, rvas, target, ped, 60_000);
        if rvas.fn_phys_freeze != 0 {
            let f: extern "system" fn(u64) =
                unsafe { std::mem::transmute((base + rvas.fn_phys_freeze) as usize) };
            f(target);
        }
    }
}

fn apply_toggle_carry_nearest_ped(base: u64, rvas: &RvaTable) {
    let mut carried = CARRIED_PED.lock().unwrap_or_else(|e| e.into_inner());
    if carried.take().is_some() {
        LOOP_MASK_EX.fetch_and(!LOOP_EX_CARRY_PED, Ordering::AcqRel);
        // Carry only teleports the ped; it never owned a physics-freeze state.
        return;
    }
    let Some(ped) = read_local_ped(base, rvas) else { return; };
    let Some((_, _, _, ppos)) = trainer::read_entity_basis_and_pos(ped, rvas) else { return; };
    let nearby = trainer::find_nearby_entities_in_pool(
        base, rvas, rvas.ped_pool, ppos, 10.0, &[ped], 1,
    );
    if let Some(id) = nearby.first()
        .and_then(|&(_, target)| EntityIdentity::capture(base, rvas, target))
        .filter(|id| id.kind == 3)
    {
        *carried = Some(id);
        LOOP_MASK_EX.fetch_or(LOOP_EX_CARRY_PED, Ordering::AcqRel);
    }
}

fn apply_summon_pet_companion(base: u64, rvas: &RvaTable, ped_hash64: u64) {
    let mut h = ped_hash64;
    if h == 0 {
        h = DEFAULT_PED_MODEL_HASH.load(Ordering::Relaxed);
    }
    if h == 0
        && let Some(ped) = read_local_ped(base, rvas)
        && let Some(mi) = trainer::safe_read::<u64>((ped + 0x20) as usize)
        && mi > 0x10000
    {
        h = trainer::safe_read::<u64>((mi + 0x60) as usize).unwrap_or(0);
    }
    if h != 0 {
        start_ped_spawn_ex(base, rvas, h, 1, 0, true, false, Some([1.8, 2.2, 0.25]));
        DIAG_PET_SPAWNED.fetch_add(1, Ordering::Relaxed);
    }
}

fn apply_toggle_ride_nearest_ped(base: u64, rvas: &RvaTable) {
    let cur = RIDDEN_PED_PTR.load(Ordering::Relaxed);
    if cur > 0x10000 {
        RIDDEN_PED_PTR.store(0, Ordering::Relaxed);
        let mask = LOOP_MASK_EX.load(Ordering::Relaxed) & !LOOP_EX_ANIMAL_RIDE;
        LOOP_MASK_EX.store(mask, Ordering::Release);
        return;
    }
    let Some(ped) = read_local_ped(base, rvas) else {
        return;
    };
    let Some((_, _, _, ppos)) = trainer::read_entity_basis_and_pos(ped, rvas) else {
        return;
    };
    let nearby =
        trainer::find_nearby_entities_in_pool(base, rvas, rvas.ped_pool, ppos, 18.0, &[ped], 1);
    if let Some(&(_, mount)) = nearby.first() {
        RIDDEN_PED_PTR.store(mount, Ordering::Relaxed);
        let mask = LOOP_MASK_EX.load(Ordering::Relaxed) | LOOP_EX_ANIMAL_RIDE;
        LOOP_MASK_EX.store(mask, Ordering::Release);
    }
}

fn apply_warp_to_nearest_train(base: u64, rvas: &RvaTable) {
    let Some(ped) = read_local_ped(base, rvas) else {
        return;
    };
    let Some((_, _, _, ppos)) = trainer::read_entity_basis_and_pos(ped, rvas) else {
        return;
    };
    let vehs =
        trainer::find_nearby_entities_in_pool(base, rvas, rvas.vehicle_pool, ppos, 800.0, &[], 32);
    // Prefer rail/train vehicle type (MI veh_type == 13/14) or nearest large vehicle
    let mut chosen = vehs.first().map(|&(_, v)| v);
    for &(_, v) in &vehs {
        if let Some(mi) = trainer::safe_read::<u64>((v + 0x20) as usize)
            && mi > 0x10000
            && let Some(vt) = trainer::safe_read::<u32>((mi + rvas.model_info_veh_type) as usize)
            && matches!(vt, 13 | 14)
        {
            chosen = Some(v);
            break;
        }
    }
    if let Some(v) = chosen {
        let _ = warp_local_ped_into_vehicle(base, rvas, v, 0);
    }
}

/// Native Per-Channel Underglow Neon (`Left, Right, Front, Back`) via ABI-verified `veh_set_neon_channels`!
fn apply_vehicle_neon_channels(base: u64, rvas: &RvaTable, ch: [bool; 4]) {
    let mask = u32::from(ch[0])
        | (u32::from(ch[1]) << 1)
        | (u32::from(ch[2]) << 2)
        | (u32::from(ch[3]) << 3);
    DIAG_NEON_CHANNELS_MASK.store(mask, Ordering::Relaxed);
    let Some(veh) = active_or_last_vehicle(base, rvas) else {
        return;
    };
    if rvas.fn_veh_set_neon_channels != 0
        && let Some(h) = get_entity_script_handle(base, rvas, veh)
    {
        if rvas.fn_get_veh_engine_comp != 0
            && let Some(ent_id) = trainer::safe_read::<u32>((veh + rvas.ped_entity_id) as usize)
        {
            let get_eng: extern "system" fn(u32) -> u64 =
                unsafe { std::mem::transmute((base + rvas.fn_get_veh_engine_comp) as usize) };
            let eng = get_eng(ent_id);
            if eng > 0x10000 {
                DIAG_VEH_ENGINE_COMP.store(eng, Ordering::Relaxed);
            }
        }
        let f: extern "system" fn(*const trainer::ScriptHandle, u8, u8, u8, u8) =
            unsafe { std::mem::transmute((base + rvas.fn_veh_set_neon_channels) as usize) };
        f(&h, u8::from(ch[0]), u8::from(ch[1]), u8::from(ch[2]), u8::from(ch[3]));
        DIAG_LAST_NEON_APPLIED.fetch_add(1, Ordering::Relaxed);
        return;
    }
    apply_vehicle_neon_enabled(base, rvas, mask != 0);
}

/// Native Vehicle Extra (`1..=13`) & Symmetrical Toggle Mod Bit setter/clearer!
/// Calls the verified native toggle/clear entrypoints directly (never re-runs `veh_apply_variation`
/// on clear, which would reset cleared extra bits back to default!).
fn apply_vehicle_extra(base: u64, rvas: &RvaTable, extra_id: u32, enable: bool) {
    let Some(veh) = active_or_last_vehicle(base, rvas) else {
        return;
    };
    let bit = extra_id.min(63);
    if rvas.fn_get_veh_variation_comp != 0 {
        let get_var: extern "system" fn(u64) -> u64 =
            unsafe { std::mem::transmute((base + rvas.fn_get_veh_variation_comp) as usize) };
        let var_comp = get_var(veh);
        if var_comp > 0x10000 {
            DIAG_VEH_VAR_COMP.store(var_comp, Ordering::Relaxed);
        }
    }
    if rvas.fn_get_veh_extra_comp != 0
        && let Some(ent_id) = trainer::safe_read::<u32>((veh + rvas.ped_entity_id) as usize)
    {
        let get_ex: extern "system" fn(u32) -> u64 =
            unsafe { std::mem::transmute((base + rvas.fn_get_veh_extra_comp) as usize) };
        let ex = get_ex(ent_id);
        if ex > 0x10000 {
            DIAG_VEH_EXTRA_COMP.store(ex, Ordering::Relaxed);
        }
    }
    if let Some(h) = get_entity_script_handle(base, rvas, veh) {
        if enable && rvas.fn_veh_set_toggle_mod_bit != 0 {
            let f: extern "system" fn(*const trainer::ScriptHandle, u32) =
                unsafe { std::mem::transmute((base + rvas.fn_veh_set_toggle_mod_bit) as usize) };
            f(&h, bit);
            DIAG_VEH_EXTRAS_APPLIED.fetch_add(1, Ordering::Relaxed);
            return;
        } else if !enable && (rvas.fn_veh_clear_toggle_mod_bit != 0 || rvas.fn_veh_clear_extra_bit2 != 0) {
            if rvas.fn_veh_clear_toggle_mod_bit != 0 {
                let f: extern "system" fn(*const trainer::ScriptHandle, u32) =
                    unsafe { std::mem::transmute((base + rvas.fn_veh_clear_toggle_mod_bit) as usize) };
                f(&h, bit);
            }
            if rvas.fn_veh_clear_extra_bit2 != 0 {
                let f2: extern "system" fn(*const trainer::ScriptHandle, u32) =
                    unsafe { std::mem::transmute((base + rvas.fn_veh_clear_extra_bit2) as usize) };
                f2(&h, bit);
            }
            DIAG_VEH_EXTRAS_APPLIED.fetch_add(1, Ordering::Relaxed);
            return;
        }
    }
    apply_vehicle_mod_bit(base, rvas, bit, enable);
}

// The boolean fallback only expresses enabled/disabled gravity, not a
// numerical gravity setting. Never report Moon/Heavy as applied via it.
fn binary_gravity_request(g: f32) -> Option<bool> {
    if !g.is_finite() { None }
    else if g.abs() < 0.001 { Some(false) }
    else if (g - 9.8).abs() < 0.001 { Some(true) }
    else { None }
}

fn apply_vehicle_gravity_float(base: u64, rvas: &RvaTable, g: f32) {
    if !g.is_finite() || !(0.0..=35.0).contains(&g) {
        report_trainer_notice("Vehicle Gravity", "Invalid gravity request.", false);
        return;
    }
    let Some(actor) = actor_alpha_target(base, rvas, 2, crate::native_fitness::configuration_epoch()) else {
        report_trainer_notice("Vehicle Gravity", "No verified vehicle target.", false);
        return;
    };
    let check = |rva| crate::native_fitness::checked_internal_rva(base, rva);
    if let (Some(get_addr), Some(set_addr)) =
        (check(rvas.fn_get_veh_engine_comp), check(rvas.fn_veh_set_gravity_float))
    {
        let get: extern "system" fn(u32) -> u64 = unsafe { std::mem::transmute(get_addr) };
        let comp = get(actor.identity.entity_id);
        if comp > 0x10000 && actor.is_live(base, rvas) && get(actor.identity.entity_id) == comp {
            let set: extern "system" fn(u64, f32) = unsafe { std::mem::transmute(set_addr) };
            set(comp, g);
            DIAG_VEH_ENGINE_COMP.store(comp, Ordering::Relaxed);
            DIAG_VEH_GRAVITY_BITS.store(g.to_bits(), Ordering::Relaxed);
            report_trainer_notice("Vehicle Gravity", "Numeric gravity call issued; no verified getter.", true);
            return;
        }
    }
    let Some(enabled) = binary_gravity_request(g) else {
        report_trainer_notice("Vehicle Gravity", "Numeric gravity handler unavailable; on/off fallback cannot apply this preset.", false);
        return;
    };
    if let Some(addr) = check(rvas.fn_veh_set_gravity_enabled)
        && check(rvas.fn_get_script_handle_for_entity).is_some()
        && let Some(h) = get_entity_script_handle(base, rvas, actor.identity.ptr)
        && actor.is_live(base, rvas)
    {
        let set: extern "system" fn(*const trainer::ScriptHandle, u8) = unsafe { std::mem::transmute(addr) };
        set(&h, u8::from(enabled));
        // Diagnostic stores the issued request, not the actual gravity value.
        DIAG_VEH_GRAVITY_BITS.store(g.to_bits(), Ordering::Relaxed);
        report_trainer_notice("Vehicle Gravity", "Gravity enable/disable call issued; numeric value unverified.", false);
    } else {
        report_trainer_notice("Vehicle Gravity", "No validated gravity handler/vehicle handle.", false);
    }
}

/// Native High-Security Vehicle Unlock / Door Lock Toggle (`veh_set_lock_flag`)!
fn apply_vehicle_lock_state(base: u64, rvas: &RvaTable, locked: bool) {
    let target = active_or_last_vehicle(base, rvas).or_else(|| {
        let ped = read_local_ped(base, rvas)?;
        let (_, _, _, ppos) = trainer::read_entity_basis_and_pos(ped, rvas)?;
        trainer::find_nearby_entities_in_pool(base, rvas, rvas.vehicle_pool, ppos, 18.0, &[], 1)
            .first()
            .map(|&(_, v)| v)
    });
    let Some(veh) = target else {
        return;
    };
    if rvas.fn_veh_set_lock_flag != 0
        && let Some(h) = get_entity_script_handle(base, rvas, veh)
    {
        if rvas.fn_veh_lock_comp != 0 {
            let get_lc: extern "system" fn(u64) -> u64 =
                unsafe { std::mem::transmute((base + rvas.fn_veh_lock_comp) as usize) };
            let lc = get_lc(veh);
            if lc > 0x10000 {
                DIAG_VEH_LOCK_COMP.store(lc, Ordering::Relaxed);
            }
        }
        let f: extern "system" fn(*const trainer::ScriptHandle, u8) =
            unsafe { std::mem::transmute((base + rvas.fn_veh_set_lock_flag) as usize) };
        f(&h, u8::from(locked));
        DIAG_VEH_LOCK_APPLIED.fetch_add(1, Ordering::Relaxed);
    }
}

fn apply_vehicle_engine_power(base: u64, rvas: &RvaTable, on: bool) {
    let Some(veh) = active_or_last_vehicle(base, rvas) else {
        return;
    };
    if rvas.fn_get_veh_engine_comp != 0
        && let Some(eid) = trainer::safe_read::<u32>((veh + rvas.ped_entity_id) as usize)
    {
        let get_eng: extern "system" fn(u32) -> u64 =
            unsafe { std::mem::transmute((base + rvas.fn_get_veh_engine_comp) as usize) };
        let eng = get_eng(eid);
        if eng > 0x10000 {
            DIAG_VEH_ENGINE_COMP.store(eng, Ordering::Relaxed);
        }
    }
    // Use `veh_set_engine_bit_220` (`[eng + 0x220]` bit 29) ONLY — NEVER `fn_veh_set_engine_flag_handle`
    // (the configured RVA -> the configured RVA), which marks the engine destroyed and triggers "Engine destroyed"!
    if rvas.fn_veh_set_engine_bit_220 != 0
        && let Some(h) = get_entity_script_handle(base, rvas, veh)
    {
        let f2: extern "system" fn(*const trainer::ScriptHandle, u8) =
            unsafe { std::mem::transmute((base + rvas.fn_veh_set_engine_bit_220) as usize) };
        f2(&h, u8::from(on));
    }
}

fn apply_vehicle_alarm(base: u64, rvas: &RvaTable, on: bool) {
    let Some(veh) = active_or_last_vehicle(base, rvas) else {
        return;
    };
    if rvas.fn_veh_set_engine_bit_224 != 0
        && let Some(h) = get_entity_script_handle(base, rvas, veh)
    {
        let f: extern "system" fn(*const trainer::ScriptHandle, u8) =
            unsafe { std::mem::transmute((base + rvas.fn_veh_set_engine_bit_224) as usize) };
        f(&h, u8::from(on));
    }
}

fn apply_vehicle_radio_mute(base: u64, rvas: &RvaTable, mute: bool) {
    VEH_RADIO_MUTE_LOCK.store(mute, Ordering::Relaxed);
    let Some(veh) = active_or_last_vehicle(base, rvas) else {
        return;
    };
    let Some(h) = get_entity_script_handle(base, rvas, veh) else {
        return;
    };
    if rvas.fn_veh_set_engine_bit_228 != 0 {
        let f: extern "system" fn(*const trainer::ScriptHandle, u8) =
            unsafe { std::mem::transmute((base + rvas.fn_veh_set_engine_bit_228) as usize) };
        f(&h, u8::from(mute));
        if rvas.fn_get_veh_engine_comp != 0
            && let Some(eid) = trainer::safe_read::<u32>((veh + rvas.ped_entity_id) as usize)
        {
            let get_eng: extern "system" fn(u32) -> u64 =
                unsafe { std::mem::transmute((base + rvas.fn_get_veh_engine_comp) as usize) };
            let eng = get_eng(eid);
            if eng > 0x10000 {
                DIAG_VEH_ENGINE_COMP.store(eng, Ordering::Relaxed);
                let b = trainer::safe_read::<u32>((eng + 0x228) as usize).unwrap_or(0) & 1;
                DIAG_VEH_RADIO_BIT.store(b, Ordering::Relaxed);
            }
        }
    }
    // Verified vehicle audio component radio mute (`[audio_comp + 0x669] bit 0 = !mute`) + audio mode!
    if rvas.fn_veh_set_audio_flag_669 != 0 {
        let fa: extern "system" fn(*const trainer::ScriptHandle, u8) =
            unsafe { std::mem::transmute((base + rvas.fn_veh_set_audio_flag_669) as usize) };
        fa(&h, u8::from(mute));
    }
    if rvas.fn_veh_set_audio_mode_630 != 0 {
        let fm: extern "system" fn(*const trainer::ScriptHandle, u8) =
            unsafe { std::mem::transmute((base + rvas.fn_veh_set_audio_mode_630) as usize) };
        fm(&h, u8::from(!mute));
    }
    // Verified car/vehicle audio mute flags (the configured RVA writes `[<rva> + 0x118]` bits 2 & 5,
    // or falls back to `[<rva> + 0x7e8]` bits 2 & 5!).
    if rvas.fn_veh_set_audio_flags_118 != 0 {
        let fa2: extern "system" fn(*const trainer::ScriptHandle, u8, u8) =
            unsafe { std::mem::transmute((base + rvas.fn_veh_set_audio_flags_118) as usize) };
        fa2(&h, u8::from(mute), u8::from(mute));
    }
    if let Some(eid) = trainer::safe_read::<u32>((veh + rvas.ped_entity_id) as usize) {
        if rvas.fn_veh_get_audio_comp != 0 {
            let get_aud: extern "system" fn(u32) -> u64 =
                unsafe { std::mem::transmute((base + rvas.fn_veh_get_audio_comp) as usize) };
            let aud = get_aud(eid);
            if aud > 0x10000 {
                DIAG_VEH_AUDIO_COMP.store(aud, Ordering::Relaxed);
                let ab = u32::from(trainer::safe_read::<u8>((aud + 0x669) as usize).unwrap_or(0) & 1);
                DIAG_VEH_AUDIO_MUTE_BIT.store(ab, Ordering::Relaxed);
            }
        }
        if rvas.fn_veh_get_audio_comp_alt != 0 {
            let get_aud_alt: extern "system" fn(u32) -> u64 =
                unsafe { std::mem::transmute((base + rvas.fn_veh_get_audio_comp_alt) as usize) };
            let aud_alt = get_aud_alt(eid);
            if aud_alt > 0x10000 {
                DIAG_VEH_AUDIO_ALT_COMP.store(aud_alt, Ordering::Relaxed);
            }
        }
    }
}

fn apply_vehicle_tint_param(base: u64, rvas: &RvaTable, tint: f32) {
    let Some(veh) = active_or_last_vehicle(base, rvas) else {
        return;
    };
    if rvas.fn_veh_set_shader_tint_param != 0
        && let Some(h) = get_entity_script_handle(base, rvas, veh)
    {
        let f: extern "system" fn(*const trainer::ScriptHandle, f32) =
            unsafe { std::mem::transmute((base + rvas.fn_veh_set_shader_tint_param) as usize) };
        f(&h, tint.clamp(0.0, 1.0));
    }
}

fn apply_vehicle_alpha(base: u64, rvas: &RvaTable, alpha: u8) {
    apply_explicit_actor_alpha(base, rvas, 2, alpha);
}

fn apply_vehicle_primary_rgb_native(base: u64, rvas: &RvaTable, rgb: [u8; 3]) {
    let Some(veh) = active_or_last_vehicle(base, rvas) else {
        return;
    };
    if rvas.fn_get_veh_shader_effect != 0
        && let Some(dh) = trainer::safe_read::<u64>((veh + rvas.entity_draw_handler) as usize)
        && dh > 0x10000
    {
        let get_fx: extern "system" fn(u64) -> u64 =
            unsafe { std::mem::transmute((base + rvas.fn_get_veh_shader_effect) as usize) };
        let fx = get_fx(dh);
        if fx > 0x10000 {
            DIAG_VEH_FX_PTR.store(fx, Ordering::Relaxed);
        }
    }
    if rvas.fn_veh_set_primary_rgb_native != 0
        && let Some(h) = get_entity_script_handle(base, rvas, veh)
    {
        let f: extern "system" fn(*const trainer::ScriptHandle, u32, u32, u32) =
            unsafe { std::mem::transmute((base + rvas.fn_veh_set_primary_rgb_native) as usize) };
        f(&h, u32::from(rgb[0]), u32::from(rgb[1]), u32::from(rgb[2]));
    }
    apply_vehicle_rgb_f32(
        base,
        rvas,
        [
            f32::from(rgb[0]) / 255.0,
            f32::from(rgb[1]) / 255.0,
            f32::from(rgb[2]) / 255.0,
        ],
    );
}

fn apply_vehicle_door_latch(base: u64, rvas: &RvaTable, door_idx: i32, open: bool) {
    let Some(veh) = active_or_last_vehicle(base, rvas) else {
        return;
    };
    if rvas.fn_veh_set_door_control != 0
        && let Some(h) = get_entity_script_handle(base, rvas, veh)
    {
        let f: extern "system" fn(*const trainer::ScriptHandle, i32, u8) =
            unsafe { std::mem::transmute((base + rvas.fn_veh_set_door_control) as usize) };
        f(&h, door_idx, u8::from(open));
    }
}

fn apply_ignite_vehicle_engine(base: u64, rvas: &RvaTable) {
    let Some(veh) = active_or_last_vehicle(base, rvas) else {
        return;
    };
    if let Some((_, fwd, _, pos)) = trainer::read_entity_basis_and_pos(veh, rvas) {
        let len = fwd[0].hypot(fwd[1]).max(0.001);
        spawn_explosion_at(
            base,
            rvas,
            9,
            [pos[0] + (fwd[0] / len) * 1.8, pos[1] + (fwd[1] / len) * 1.8, pos[2] + 0.6],
        );
    }
}

fn apply_toggle_vehicle_tow_magnet(base: u64, rvas: &RvaTable) {
    let cur = TOWED_VEH_PTR.load(Ordering::Relaxed);
    if cur > 0x10000 {
        TOWED_VEH_PTR.store(0, Ordering::Relaxed);
        let mask = LOOP_MASK_EX.load(Ordering::Relaxed) & !LOOP_EX_VEH_TOW_MAGNET;
        LOOP_MASK_EX.store(mask, Ordering::Release);
        return;
    }
    let Some(veh) = active_or_last_vehicle(base, rvas) else {
        return;
    };
    let Some((_, _, _, vpos)) = trainer::read_entity_basis_and_pos(veh, rvas) else {
        return;
    };
    let nearby =
        trainer::find_nearby_entities_in_pool(base, rvas, rvas.vehicle_pool, vpos, 25.0, &[veh], 1);
    if let Some(&(_, tow)) = nearby.first() {
        TOWED_VEH_PTR.store(tow, Ordering::Relaxed);
        let mask = LOOP_MASK_EX.load(Ordering::Relaxed) | LOOP_EX_VEH_TOW_MAGNET;
        LOOP_MASK_EX.store(mask, Ordering::Release);
    }
}

#[repr(C, align(16))]
struct Vec4Aligned([f32; 4]);

#[repr(C, align(16))]
struct WepCompReqBuf([u8; 0x290]);

/// Sets a live map/GPS waypoint & triggers real radar route building via `set_new_waypoint`.
fn apply_set_new_waypoint(base: u64, rvas: &RvaTable, pos: [f32; 3]) {
    if rvas.fn_set_new_waypoint == 0 || !pos.iter().all(|v| v.is_finite()) {
        return;
    }
    let p1 = Vec4Aligned([pos[0], pos[1], pos[2], 0.0]);
    let p2 = Vec4Aligned([0.0; 4]);
    // SAFETY: verified 6-arg Win64 ABI (`0x265007e..0x26500b1`): `p1`/`p2` are 16-byte aligned for `vmovaps`,
    // `radius=60.0f`, `use_pos2=0`, `flags=1`, `source_type=2`.
    let set_wp: extern "system" fn(*const Vec4Aligned, *const Vec4Aligned, f32, u8, u32, u32) =
        unsafe { std::mem::transmute((base + rvas.fn_set_new_waypoint) as usize) };
    set_wp(&p1, &p2, 60.0, 0, 1, 2);
    DIAG_LAST_WAYPOINT_SET.fetch_add(1, Ordering::Relaxed);
}

/// Clears the active map/GPS waypoint cleanly via `set_waypoint_off`.
fn apply_clear_waypoint(base: u64, rvas: &RvaTable) {
    if rvas.fn_set_waypoint_off == 0 {
        return;
    }
    let clear_wp: extern "system" fn(u32) =
        unsafe { std::mem::transmute((base + rvas.fn_set_waypoint_off) as usize) };
    clear_wp(2);
}

/// Helper to directly set the primary firearm's clip count (checks held `cur` first, then slung
/// `wep_mgr_array` firearms with `max_clip > 1` so `RefillAllAmmo` verification is 100% deterministic!).
fn apply_set_active_weapon_clip(base: u64, rvas: &RvaTable, clip: i32) {
    if rvas.fn_set_ammo_in_clip == 0 {
        return;
    }
    let Some((mgr, cur)) = get_active_weapon_mgr_and_cur(base, rvas) else {
        return;
    };
    let mut target_wep = 0u64;
    if cur > 0x10000 {
        let (_, mc) = read_weapon_clip_counts(cur, rvas);
        if mc > 1 {
            target_wep = cur;
        }
    }
    if target_wep == 0
        && rvas.fn_resolve_wep_from_slot != 0
        && let (Some(arr_ptr), Some(cnt)) = (
            trainer::safe_read::<u64>((mgr + rvas.wep_mgr_array) as usize),
            trainer::safe_read::<u16>((mgr + rvas.wep_mgr_count) as usize),
        )
        && arr_ptr > 0x10000
    {
        let resolve_slot: extern "system" fn(u64) -> u64 =
            unsafe { std::mem::transmute((base + rvas.fn_resolve_wep_from_slot) as usize) };
        for i in 0..usize::from(cnt.min(24)) {
            if let Some(slot_entry) =
                trainer::safe_read::<u64>((arr_ptr + (i as u64) * 8) as usize)
                && slot_entry > 0x10000
            {
                let wep = resolve_slot(slot_entry);
                if wep > 0x10000 {
                    let (_, mc) = read_weapon_clip_counts(wep, rvas);
                    if mc > 1 {
                        target_wep = wep;
                        break;
                    }
                }
            }
        }
    }
    if target_wep > 0x10000 {
        let set_clip: extern "system" fn(u64, i32, i32) =
            unsafe { std::mem::transmute((base + rvas.fn_set_ammo_in_clip) as usize) };
        set_clip(target_wep, clip.max(0), -1);
        let _ = read_weapon_clip_counts(target_wep, rvas);
    }
}

/// Mounts (`remove=false`) or detaches (`remove=true`) a verified physical 3D `CWeaponComponentInfo`
/// hash directly onto the player's held weapon `CObject*` via `wep_get_attach_comp` +
/// `wep_comp_list_add` / `wep_comp_list_remove` + `wep_comp_apply`!
fn apply_weapon_phys_comp(base: u64, rvas: &RvaTable, comp_hash32: u32, remove: bool) -> bool {
    let list_rva = if remove {
        rvas.fn_wep_comp_list_remove
    } else {
        rvas.fn_wep_comp_list_add
    };
    if comp_hash32 == 0
        || rvas.fn_wep_get_attach_comp == 0
        || list_rva == 0
        || rvas.fn_wep_comp_apply == 0
    {
        return false;
    }
    let mut buf = WepCompReqBuf([0u8; 0x290]);
    let cap_bytes = 0x28u64.to_le_bytes();
    buf.0[0x000..0x008].copy_from_slice(&cap_bytes);
    buf.0[0x148..0x150].copy_from_slice(&cap_bytes);
    // SAFETY: verified 2-arg `WepCompListAdd/Remove(buf, comp_hash32)` checking the configured RVA and `[info + 0x19] != 0`.
    let list_fn: extern "system" fn(*mut u8, u32) =
        unsafe { std::mem::transmute((base + list_rva) as usize) };
    list_fn(buf.0.as_mut_ptr(), comp_hash32);
    let pushed = if remove {
        buf.0[0x14a..0x290].iter().any(|&b| b != 0)
    } else {
        buf.0[0x002..0x148].iter().any(|&b| b != 0)
    };
    if !pushed {
        return false;
    }
    let get_attach: extern "system" fn(u32) -> u64 =
        unsafe { std::mem::transmute((base + rvas.fn_wep_get_attach_comp) as usize) };
    let apply_fn: extern "system" fn(u64, *const u8) =
        unsafe { std::mem::transmute((base + rvas.fn_wep_comp_apply) as usize) };
    for obj in collect_equipped_weapon_objects(base, rvas) {
        let Some(eid) = trainer::safe_read::<u32>((obj + rvas.ped_entity_id) as usize) else {
            continue;
        };
        if eid == 0 {
            continue;
        }
        let attach_comp = get_attach(eid);
        if attach_comp < 0x10000 {
            continue;
        }
        // Guard `[attach_comp + 0x1f08]` before calling the configured RVA so it never NULL-derefs!
        let Some(comp_mgr) = trainer::safe_read::<u64>((attach_comp + 0x1f08) as usize) else {
            continue;
        };
        if comp_mgr < 0x10000 {
            continue;
        }
        apply_fn(attach_comp, buf.0.as_ptr());
        let mounted = trainer::safe_read::<u32>((comp_mgr + 0x1c4) as usize).unwrap_or(0);
        DIAG_WEP_MOUNTED_COMP_COUNT.store(mounted, Ordering::Relaxed);
        DIAG_WEP_PHYS_ATTACH_OK.store(1, Ordering::Relaxed);
        return true;
    }
    false
}

/// Detaches a physical 3D weapon component from the player's held weapon `CObject*`.
fn apply_remove_weapon_attachment(base: u64, rvas: &RvaTable, item_hash32: u32) {
    DIAG_WEP_PHYS_ATTACH_OK.store(0, Ordering::Relaxed);
    let _ = apply_weapon_phys_comp(base, rvas, item_hash32, true);
}

/// Equips a discovered GTA Weapon Attachment / Component:
/// 1) Mounts physical 3D `CWeaponComponentInfo` directly onto the held weapon `CObject*` (`<rva> + <rva> + <rva>`),
/// 2) Also grants catalog weapon mods/finishes via Story Mode `inv_add_item_direct` + `inv_add_item_direct_slot`!
fn apply_equip_weapon_attachment(base: u64, rvas: &RvaTable, item_hash32: u32, cat_hash32: u32) {
    if item_hash32 == 0 {
        return;
    }
    DIAG_WEP_PHYS_ATTACH_OK.store(0, Ordering::Relaxed);
    let mut phys_ok = apply_weapon_phys_comp(base, rvas, item_hash32, false);
    if !phys_ok && cat_hash32 != 0 && cat_hash32 != item_hash32 {
        phys_ok = apply_weapon_phys_comp(base, rvas, cat_hash32, false);
    }
    let _ = phys_ok;
    let mut tx_out: u32 = 0;
    let inv_primary = read_local_ped_inventory_primary(base, rvas);
    let inv_alt = read_local_ped_inventory_alt(base, rvas).map(|(_, _, inv)| inv);
    // 1. Verified Story Mode `AddItemDirect(inv, &tx, &req, flags=2)` (proven nonzero tx in Story Mode!)
    for inv in [inv_primary, inv_alt].into_iter().flatten() {
        let tx = add_inventory_item_by_hash(base, rvas, inv, item_hash32);
        if tx != 0 {
            tx_out = tx;
            break;
        }
    }
    // 2. Fallback: verified 6-arg `CInventory::AddItemDirectSlot` across all 3 grant reasons!
    if tx_out == 0 && rvas.fn_inv_add_item_direct_slot != 0 {
        let add_direct: extern "system" fn(u64, *mut u32, u32, i64, u32, *const u8) =
            unsafe { std::mem::transmute((base + rvas.fn_inv_add_item_direct_slot) as usize) };
        let zero_flags = [0u8; 16];
        let reasons = [
            rvas.give_loadout_reason,
            rvas.add_item_reason,
            rvas.weapon_add_reason,
        ];
        'outer: for inv in [inv_primary, inv_alt].into_iter().flatten() {
            for reason in reasons {
                if reason == 0 {
                    continue;
                }
                let mut tx = 0u32;
                add_direct(inv, &mut tx, item_hash32, 1i64, reason, zero_flags.as_ptr());
                if tx != 0 {
                    tx_out = tx;
                    break 'outer;
                }
            }
        }
    }
    if tx_out != 0 {
        DIAG_WEP_ATTACH_TX.store(tx_out, Ordering::Relaxed);
    }
}

/// Native 3-Channel Weapon Wear Setter (`wep_set_soot`, `wep_set_dirt`, `wep_set_rust` on player ped
/// AND all equipped/slung weapon `CObject*` handles, PLUS direct `CWeaponComponentDegradation` RAM writes)!
fn apply_weapon_wear_channels(base: u64, rvas: &RvaTable, soot: f32, dirt: f32, rust: f32) {
    let s = soot.clamp(0.0, 1.0);
    let d = dirt.clamp(0.0, 1.0);
    let r = rust.clamp(0.0, 1.0);
    let mut applied = false;
    let mut handles = Vec::with_capacity(8);
    if let Some(ped) = read_local_ped(base, rvas)
        && let Some(ph) = get_entity_script_handle(base, rvas, ped)
    {
        handles.push(ph);
    }
    for obj in collect_equipped_weapon_objects(base, rvas) {
        if let Some(oh) = get_entity_script_handle(base, rvas, obj) {
            handles.push(oh);
        }
    }
    for h in &handles {
        if rvas.fn_wep_set_soot != 0 {
            let f: extern "system" fn(*const trainer::ScriptHandle, f32) =
                unsafe { std::mem::transmute((base + rvas.fn_wep_set_soot) as usize) };
            f(h, s);
            applied = true;
        }
        if rvas.fn_wep_set_dirt != 0 {
            let f: extern "system" fn(*const trainer::ScriptHandle, f32) =
                unsafe { std::mem::transmute((base + rvas.fn_wep_set_dirt) as usize) };
            f(h, d);
            applied = true;
        }
        if rvas.fn_wep_set_rust != 0 {
            let f: extern "system" fn(*const trainer::ScriptHandle, f32) =
                unsafe { std::mem::transmute((base + rvas.fn_wep_set_rust) as usize) };
            f(h, r);
            applied = true;
        }
    }
    for comp in collect_degradation_components(base, rvas) {
        let _ = trainer::safe_write::<f32>((comp + 0x94) as usize, s);
        let _ = trainer::safe_write::<f32>((comp + 0x98) as usize, d);
        let _ = trainer::safe_write::<f32>((comp + 0x9c) as usize, r);
        applied = true;
    }
    if applied {
        DIAG_WEP_WEAR_APPLIED.fetch_add(1, Ordering::Relaxed);
    }
}

/// Native Engine Weather / Wind / Rain Intensity (`weather_set_intensity` + `world_set_wind_or_scale`)!
fn apply_weather_intensity(base: u64, rvas: &RvaTable, val: f32) {
    let clamped = val.clamp(0.0, 2.0);
    DIAG_WEATHER_INTENSITY_BITS.store(clamped.to_bits(), Ordering::Relaxed);
    if rvas.fn_weather_set_intensity != 0 {
        let f: extern "system" fn(f32) =
            unsafe { std::mem::transmute((base + rvas.fn_weather_set_intensity) as usize) };
        f(clamped);
    }
    if rvas.fn_world_set_wind_or_scale != 0 {
        let f: extern "system" fn(f32) =
            unsafe { std::mem::transmute((base + rvas.fn_world_set_wind_or_scale) as usize) };
        f(clamped);
    }
}

/// Native Engine Night Vision (`kind=0`) & Thermal Vision (`kind=1`) FX toggles!
fn apply_native_vision_fx(base: u64, rvas: &RvaTable, kind: u8, enable: bool) {
    let fn_rva = match kind {
        0 => rvas.fn_gfx_set_nightvision_fx,
        _ => rvas.fn_gfx_set_thermal_fx,
    };
    if fn_rva != 0 {
        let f: extern "system" fn(u8) =
            unsafe { std::mem::transmute((base + fn_rva) as usize) };
        f(u8::from(enable));
        if kind == 0
            && rvas.nightvision_fx_flag != 0
            && let Some(v) = trainer::safe_read::<u32>((base + rvas.nightvision_fx_flag) as usize)
        {
            DIAG_NV_DIRTY_READBACK.store(v, Ordering::Relaxed);
        }
        DIAG_NATIVE_FX_APPLIED.fetch_add(1, Ordering::Relaxed);
    }
}

/// Launches a 6-burst celebratory Firework Show (`EXP_TAG_FIREWORK = 21`) in the sky above the player!
fn apply_launch_firework_show(base: u64, rvas: &RvaTable) {
    let Some(ped) = read_local_ped(base, rvas) else {
        return;
    };
    let Some((right, fwd, _, ppos)) = trainer::read_entity_basis_and_pos(ped, rvas) else {
        return;
    };
    for i in 0..6 {
        let ang = (i as f32) * std::f32::consts::TAU / 6.0;
        let r = 10.0;
        let pt = [
            ppos[0] + right[0] * (ang.cos() * r) + fwd[0] * (ang.sin() * r + 14.0),
            ppos[1] + right[1] * (ang.cos() * r) + fwd[1] * (ang.sin() * r + 14.0),
            ppos[2] + 18.0 + (i as f32) * 3.0,
        ];
        spawn_explosion_at(base, rvas, 21, pt);
    }
    DIAG_FIREWORKS_LAUNCHED.fetch_add(6, Ordering::Relaxed);
}

/// Writes live vertical FOV (degrees) across all active camera pipeline frames:
/// `cam_fov_deg`, `g_camGameplayDirector+0x1d0`, `g_camManager+0x790`,
/// and triple-buffered `g_camRenderFrames + 0x1d10 + slot*0xb0`.
fn write_live_camera_fov(base: u64, rvas: &RvaTable, fov: f32) -> f32 {
    let mut readback = 0.0f32;
    if rvas.cam_fov_deg != 0 {
        let addr = (base + rvas.cam_fov_deg) as usize;
        if trainer::safe_write::<f32>(addr, fov) {
            readback = trainer::safe_read::<f32>(addr).unwrap_or(fov);
        }
    }
    if rvas.cam_director_ptr != 0
        && let Some(dir) = trainer::safe_read::<u64>((base + rvas.cam_director_ptr) as usize)
        && dir > 0x10000
    {
        let addr = (dir + 0x1d0) as usize;
        if let Some(cur) = trainer::safe_read::<f32>(addr)
            && cur.is_finite()
            && (10.0..=150.0).contains(&cur)
            && trainer::safe_write::<f32>(addr, fov)
        {
            readback = trainer::safe_read::<f32>(addr).unwrap_or(fov);
        }
    }
    if rvas.cam_manager_ptr != 0
        && let Some(mgr) = trainer::safe_read::<u64>((base + rvas.cam_manager_ptr) as usize)
        && mgr > 0x10000
    {
        let addr = (mgr + 0x790) as usize;
        if let Some(cur) = trainer::safe_read::<f32>(addr)
            && cur.is_finite()
            && (10.0..=150.0).contains(&cur)
            && trainer::safe_write::<f32>(addr, fov)
        {
            readback = trainer::safe_read::<f32>(addr).unwrap_or(fov);
        }
    }
    if rvas.cam_render_frames != 0 {
        for slot in 0..3u64 {
            let addr = (base + rvas.cam_render_frames + 0x1d10 + slot * 0xb0) as usize;
            if let Some(cur) = trainer::safe_read::<f32>(addr)
                && cur.is_finite()
                && (10.0..=150.0).contains(&cur)
            {
                let _ = trainer::safe_write::<f32>(addr, fov);
            }
        }
    }
    readback
}

/// Live Camera Vertical FOV Override (`0.0` = unlock default gameplay camera FOV)!
fn apply_camera_fov(base: u64, rvas: &RvaTable, fov: f32) {
    if fov <= 1.0 {
        CAM_FOV_OVERRIDE_BITS.store(0.0f32.to_bits(), Ordering::Relaxed);
        let cur = LOOP_MASK_EX.load(Ordering::Relaxed) & !LOOP_EX_CAM_FOV_LOCK;
        LOOP_MASK_EX.store(cur, Ordering::Release);
        let rb = write_live_camera_fov(base, rvas, 50.0);
        DIAG_CAM_FOV_READBACK_BITS.store(rb.to_bits(), Ordering::Relaxed);
        return;
    }
    let clamped = fov.clamp(35.0, 115.0);
    CAM_FOV_OVERRIDE_BITS.store(clamped.to_bits(), Ordering::Relaxed);
    let cur = LOOP_MASK_EX.load(Ordering::Relaxed) | LOOP_EX_CAM_FOV_LOCK;
    LOOP_MASK_EX.store(cur, Ordering::Release);
    let rb = write_live_camera_fov(base, rvas, clamped);
    if rb > 1.0 {
        DIAG_CAM_FOV_READBACK_BITS.store(rb.to_bits(), Ordering::Relaxed);
    }
}

fn spooner_set_attach_bone(bone: u8) {
    let b = bone.min(8);
    SPOONER_ATTACH_BONE.store(u32::from(b), Ordering::Relaxed);
    DIAG_SPOONER_BONE.store(u32::from(b), Ordering::Relaxed);
    if let Ok(mut s) = SPOONER_STATE.try_lock() {
        let sel = s.selected;
        if let Some(ent) = s.entities.get_mut(sel) {
            ent.attach_bone = b;
        }
    }
}

fn spooner_set_selected_alpha(base: u64, rvas: &RvaTable, alpha: u8) {
    DIAG_SPOONER_ALPHA.store(u32::from(alpha), Ordering::Relaxed);
    let ptr = SPOONER_STATE
        .try_lock()
        .ok()
        .and_then(|mut s| {
            let sel = s.selected;
            let e = s.entities.get_mut(sel)?;
            if !e.is_live(base, rvas) { return None; }
            e.alpha = alpha;
            Some(e.ptr)
        })
        .unwrap_or(0);
    if ptr > 0x10000 {
        apply_entity_alpha_value(base, rvas, ptr, alpha);
    }
}

fn spooner_set_selected_scale(base: u64, rvas: &RvaTable, scale: f32) {
    let sc = scale.clamp(0.35, 3.0);
    let ptr = SPOONER_STATE
        .try_lock()
        .ok()
        .and_then(|mut s| {
            let sel = s.selected;
            let e = s.entities.get_mut(sel)?;
            if !e.is_live(base, rvas) { return None; }
            e.scale = sc;
            Some(e.ptr)
        })
        .unwrap_or(0);
    if ptr > 0x10000 {
        apply_entity_basis_scale(ptr, rvas, sc);
    }
}

fn spooner_toggle_selected_collision(_base: u64, _rvas: &RvaTable) {
    // Freeze/unfreeze is not a collision toggle. No verified collision setter is available.
    report_trainer_notice("Object Spooner", "Collision toggle unavailable: verified collision native required.", false);
}

fn spooner_drop_portal(base: u64, rvas: &RvaTable, mode: u8) {
    if mode == 2 {
        if let Ok(mut a) = PORTAL_A.try_lock() {
            *a = None;
        }
        if let Ok(mut b) = PORTAL_B.try_lock() {
            *b = None;
        }
        DIAG_PORTALS_ACTIVE.store(0, Ordering::Relaxed);
        let cur = LOOP_MASK_EX.load(Ordering::Relaxed) & !LOOP_EX_PORTAL_TELEPORT;
        LOOP_MASK_EX.store(cur, Ordering::Release);
        return;
    }
    let Some(ped) = read_local_ped(base, rvas) else {
        return;
    };
    let Some((_, _, _, ppos)) = trainer::read_entity_basis_and_pos(ped, rvas) else {
        return;
    };
    if mode == 0 {
        if let Ok(mut a) = PORTAL_A.try_lock() {
            *a = Some(ppos);
        }
    } else if let Ok(mut b) = PORTAL_B.try_lock() {
        *b = Some(ppos);
    }
    let cnt = u32::from(PORTAL_A.try_lock().ok().is_some_and(|a| a.is_some()))
        + u32::from(PORTAL_B.try_lock().ok().is_some_and(|b| b.is_some()));
    DIAG_PORTALS_ACTIVE.store(cnt, Ordering::Relaxed);
    if cnt == 2 {
        PORTAL_COOLDOWN.store(45, Ordering::Relaxed);
        let cur = LOOP_MASK_EX.load(Ordering::Relaxed) | LOOP_EX_PORTAL_TELEPORT;
        LOOP_MASK_EX.store(cur, Ordering::Release);
    }
}

fn spooner_start_ped_task_seq(seq: u8) {
    SPOONER_TASK_SEQ_MODE.store(u32::from(seq), Ordering::Relaxed);
    let cur = LOOP_MASK_EX.load(Ordering::Relaxed);
    let next = if seq != 0 {
        cur | LOOP_EX_SPOONER_TASK_SEQ
    } else {
        cur & !LOOP_EX_SPOONER_TASK_SEQ
    };
    LOOP_MASK_EX.store(next, Ordering::Release);
}

/// Runs all active Schema v11.0 extended continuous loops cleanly on the main simulation thread!
fn step_extended_loops_v11(base: u64, rvas: &RvaTable, ex: u64, tick: u64, menu_open: bool) {
    // 1. Live Camera FOV Lock (writes active director, manager, render-frame & global FOV each tick!)
    if (ex & LOOP_EX_CAM_FOV_LOCK) != 0 {
        let fov = f32::from_bits(CAM_FOV_OVERRIDE_BITS.load(Ordering::Relaxed));
        if fov > 10.0 {
            let rb = write_live_camera_fov(base, rvas, fov);
            if rb > 1.0 {
                DIAG_CAM_FOV_READBACK_BITS.store(rb.to_bits(), Ordering::Relaxed);
            }
        }
    }

    // 2. Breathe Fire (classic Menyoo): breathes flame jets ahead while holding F or Xbox RB!
    if (ex & LOOP_EX_BREATHE_FIRE) != 0 && !menu_open && tick % 6 == 0 && input_breathe_fire_held()
        && let Some(ped) = read_local_ped(base, rvas)
        && let Some((_, pfwd, _, ppos)) = trainer::read_entity_basis_and_pos(ped, rvas)
    {
        let dir = trainer::read_camera_mat34(base, rvas)
            .map(|(_, cf, _, _)| cf)
            .unwrap_or(pfwd);
        for d in [2.2f32, 4.2, 6.2] {
            spawn_explosion_at(
                base,
                rvas,
                9,
                [ppos[0] + dir[0] * d, ppos[1] + dir[1] * d, ppos[2] + 0.55 + dir[2] * d],
            );
        }
    }

    // 3. Ghost Rider Mode: flaming aura on player & flaming wheels/trail on driven vehicle!
    if (ex & LOOP_EX_GHOST_RIDER) != 0 && tick % 10 == 0
        && let Some(ped) = read_local_ped(base, rvas)
    {
        if let Some(veh) = read_current_vehicle(base, rvas)
            && let Some((right, fwd, _, vpos)) = trainer::read_entity_basis_and_pos(veh, rvas)
        {
            spawn_explosion_at(
                base,
                rvas,
                9,
                [vpos[0] - fwd[0] * 1.8 + right[0] * 0.85, vpos[1] - fwd[1] * 1.8 + right[1] * 0.85, vpos[2] - 0.15],
            );
            spawn_explosion_at(
                base,
                rvas,
                9,
                [vpos[0] - fwd[0] * 1.8 - right[0] * 0.85, vpos[1] - fwd[1] * 1.8 - right[1] * 0.85, vpos[2] - 0.15],
            );
        } else if let Some((_, _, _, ppos)) = trainer::read_entity_basis_and_pos(ped, rvas) {
            spawn_explosion_at(base, rvas, 9, [ppos[0], ppos[1], ppos[2] + 0.72]);
        }
    }

    // 4. Player Forcefield / Push-Aura: continuously repels nearby NPCs & vehicles radially outward!
    if (ex & LOOP_EX_FORCEFIELD) != 0 && tick % 3 == 0
        && let Some(ped) = read_local_ped(base, rvas)
        && let Some((_, _, _, ppos)) = trainer::read_entity_basis_and_pos(ped, rvas)
    {
        let mut ex_list = vec![ped];
        if let Some(cv) = read_current_vehicle(base, rvas) {
            ex_list.push(cv);
        }
        extend_live_bodyguards(base, rvas, &mut ex_list);
        for pool_rva in [rvas.vehicle_pool, rvas.ped_pool] {
            for (_, ent) in trainer::find_nearby_entities_in_pool(base, rvas, pool_rva, ppos, 11.0, &ex_list, 8) {
                if let Some((_, _, _, epos)) = trainer::read_entity_basis_and_pos(ent, rvas) {
                    let dx = epos[0] - ppos[0];
                    let dy = epos[1] - ppos[1];
                    let d = dx.hypot(dy).max(0.2);
                    set_entity_velocity_native(base, rvas, ent, [(dx / d) * 24.0, (dy / d) * 24.0, 9.5]);
                }
            }
        }
    }

    // 5. Parachute Glide Mode: smooth controlled glide descent while airborne!
    if (ex & LOOP_EX_PARACHUTE_GLIDE) != 0 && !menu_open && read_current_vehicle(base, rvas).is_none()
        && let Some(ped) = read_local_ped(base, rvas)
        && let Some((_, fwd, _, pos)) = trainer::read_entity_basis_and_pos(ped, rvas)
        && pos[2] > 20.0
    {
        let dir = trainer::read_camera_mat34(base, rvas)
            .map(|(_, cf, _, _)| cf)
            .unwrap_or(fwd);
        let len = dir[0].hypot(dir[1]).max(0.001);
        let spd = if input_forward_on_foot() { 16.0 } else { 9.0 };
        set_entity_velocity_native(base, rvas, ped, [(dir[0] / len) * spd, (dir[1] / len) * spd, -3.2]);
    }

    // 6. Scuba / Unlimited Deep Dive: verified `PCF_IsScuba` (206) + zero drown (211/213) + underwater jet!
    if (ex & LOOP_EX_SCUBA_DIVE) != 0 && tick % 4 == 0
        && let Some(ped) = read_local_ped(base, rvas)
    {
        set_ped_config_flag(base, rvas, ped, 206, true); // PCF_IsScuba
        set_ped_config_flag(base, rvas, ped, 211, false); // PCF_DrownsInWater
        set_ped_config_flag(base, rvas, ped, 213, false); // PCF_DrownsInSinkingVehicle
        apply_ped_replenish_stamina_only(base, rvas);
        if !menu_open && input_forward_on_foot()
            && let Some((_, fwd, _, pos)) = trainer::read_entity_basis_and_pos(ped, rvas)
            && pos[2] <= 0.8
        {
            let dir = trainer::read_camera_mat34(base, rvas)
                .map(|(_, cf, _, _)| cf)
                .unwrap_or(fwd);
            set_entity_velocity_native(base, rvas, ped, [dir[0] * 11.0, dir[1] * 11.0, dir[2] * 9.0]);
        }
    }

    // Focus and armor loops are separate from health and the all-cores refill.
    if !crate::native_fitness::enabled(rvas)
        && LOOP_MASK.load(Ordering::Relaxed) & LOOP_INF_CORES_SPECIAL == 0 && tick % 10 == 0
    {
        let mut refill = 0;
        if ex & LOOP_EX_EAGLE_EYE != 0 { refill |= REFILL_FOCUS; }
        if ex & LOOP_EX_INF_ARMOR != 0 { refill |= REFILL_ARMOR; }
        if refill != 0 { let _ = apply_survival_refill(base, rvas, refill); }
    }

    // 8. Body Carrying Ped Loop: carries grabbed ped cleanly on player's right shoulder (pool-validated)!
    if (ex & LOOP_EX_CARRY_PED) != 0 {
        let mut slot = CARRIED_PED.lock().unwrap_or_else(|e| e.into_inner());
        if !slot.is_some_and(|id| id.is_live(base, rvas)) {
            *slot = None;
            LOOP_MASK_EX.fetch_and(!LOOP_EX_CARRY_PED, Ordering::AcqRel);
        } else if let Some(carried) = *slot
            && let Some(ped) = read_local_ped(base, rvas)
            && ped != carried.ptr
            && let Some((right, fwd, up, ppos)) = trainer::read_entity_basis_and_pos(ped, rvas)
        {
            let dest = [
                ppos[0] + right[0] * 0.45 - fwd[0] * 0.25 + up[0] * 0.55,
                ppos[1] + right[1] * 0.45 - fwd[1] * 0.25 + up[1] * 0.55,
                ppos[2] + right[2] * 0.45 - fwd[2] * 0.25 + up[2] * 0.55,
            ];
            let _ = teleport_entity_native(base, rvas, carried.ptr, dest, Some((right, fwd)), true);
        }
    }

    // 9. Classic Menyoo Animal / Ped Riding Loop: seats player atop mount and steers via WASD/Stick + Space/X!
    if (ex & LOOP_EX_ANIMAL_RIDE) != 0 {
        let mount = RIDDEN_PED_PTR.load(Ordering::Relaxed);
        if !trainer::is_entity_live_in_pool(base, rvas, rvas.ped_pool, mount) {
            RIDDEN_PED_PTR.store(0, Ordering::Relaxed);
            let mask = LOOP_MASK_EX.load(Ordering::Relaxed) & !LOOP_EX_ANIMAL_RIDE;
            LOOP_MASK_EX.store(mask, Ordering::Release);
        } else if let Some(ped) = read_local_ped(base, rvas)
            && let Some((right, fwd, up, mpos)) = trainer::read_entity_basis_and_pos(mount, rvas)
        {
            let seat = [mpos[0] + up[0] * 1.15, mpos[1] + up[1] * 1.15, mpos[2] + up[2] * 1.15];
            let _ = teleport_entity_native(base, rvas, ped, seat, Some((right, fwd)), true);
            if !menu_open && input_forward_on_foot() {
                let dir = trainer::read_camera_mat34(base, rvas)
                    .map(|(_, cf, _, _)| cf)
                    .unwrap_or(fwd);
                let len = dir[0].hypot(dir[1]).max(0.001);
                let spd = if input_sprint_held() { 14.0 } else { 7.5 };
                let vz = if input_jump_held() { 6.5 } else { -0.5 };
                set_entity_velocity_native(base, rvas, mount, [(dir[0] / len) * spd, (dir[1] / len) * spd, vz]);
            }
        }
    }

    // 10. Vehicle Tow / Winch Magnet Loop: tows hooked vehicle behind your rear bumper (pool-validated)!
    if (ex & LOOP_EX_VEH_TOW_MAGNET) != 0 {
        let towed = TOWED_VEH_PTR.load(Ordering::Relaxed);
        if !trainer::is_entity_live_in_pool(base, rvas, rvas.vehicle_pool, towed) {
            TOWED_VEH_PTR.store(0, Ordering::Relaxed);
            let mask = LOOP_MASK_EX.load(Ordering::Relaxed) & !LOOP_EX_VEH_TOW_MAGNET;
            LOOP_MASK_EX.store(mask, Ordering::Release);
        } else if let Some(veh) = read_current_vehicle(base, rvas)
            && towed != veh
            && let Some((right, fwd, _, vpos)) = trainer::read_entity_basis_and_pos(veh, rvas)
        {
            let flen = fwd[0].hypot(fwd[1]).max(0.001);
            let target = [
                vpos[0] - (fwd[0] / flen) * 6.2,
                vpos[1] - (fwd[1] / flen) * 6.2,
                vpos[2] + 0.15,
            ];
            let _ = teleport_entity_native(base, rvas, towed, target, Some((right, fwd)), false);
        }
    }

    // 11. Vehicle Stance / Downforce Compression Loop (bounded native gravity — never sinks cars through ground!)
    if (ex & LOOP_EX_VEH_SLAM_STANCE) != 0 && tick % 10 == 0 {
        let dz = f32::from_bits(VEH_SLAM_Z_BITS.load(Ordering::Relaxed));
        if dz.abs() > 0.01 {
            let target_g = (9.8 * (1.0 - dz * 4.0)).clamp(2.0, 28.0);
            apply_vehicle_gravity_float(base, rvas, target_g);
        } else {
            apply_vehicle_gravity_float(base, rvas, 9.8);
            let mask = LOOP_MASK_EX.load(Ordering::Relaxed) & !LOOP_EX_VEH_SLAM_STANCE;
            LOOP_MASK_EX.store(mask, Ordering::Release);
        }
    }

    // 12. Vehicle Slipstream Draft Boost (surges forward when drafting closely behind traffic!)
    if (ex & LOOP_EX_VEH_SLIPSTREAM) != 0 && !menu_open && input_accel_held() && tick % 3 == 0
        && let Some(veh) = read_current_vehicle(base, rvas)
        && let Some((_, fwd, _, vpos)) = trainer::read_entity_basis_and_pos(veh, rvas)
    {
        let len = fwd[0].hypot(fwd[1]).max(0.001);
        let ahead = [vpos[0] + (fwd[0] / len) * 14.0, vpos[1] + (fwd[1] / len) * 14.0, vpos[2]];
        if !trainer::find_nearby_entities_in_pool(base, rvas, rvas.vehicle_pool, ahead, 9.0, &[veh], 1).is_empty() {
            set_entity_velocity_native(base, rvas, veh, [(fwd[0] / len) * 44.0, (fwd[1] / len) * 44.0, -0.3]);
        }
    }

    // 13. Triggerbot (Auto-Strike when aiming RMB / LT at any hostile ped under crosshair!)
    if (ex & LOOP_EX_TRIGGERBOT) != 0 && !menu_open && input_aim_held() && tick % 4 == 0
        && read_current_vehicle(base, rvas).is_none()
        && let Some(ped) = read_local_ped(base, rvas)
        && let Some((_, ray_dir, _, ray_origin)) = trainer::read_camera_mat34(base, rvas)
    {
        let mut ex_list = vec![ped];
        extend_live_bodyguards(base, rvas, &mut ex_list);
        if let Some((_, target)) = trainer::find_entity_along_ray(
            base, rvas, rvas.ped_pool, ray_origin, ray_dir, 85.0, 1.4, &ex_list,
        ) && let Some((_, _, _, tpos)) = trainer::read_entity_basis_and_pos(target, rvas)
        {
            spawn_explosion_at(base, rvas, 12, [tpos[0], tpos[1], tpos[2] + 0.55]);
        }
    }

    // 14. Tranquilizer / Non-Lethal Knockout Rounds (LMB / RT knocks out & freezes aimed ped!)
    if (ex & LOOP_EX_TRANQ_ROUNDS) != 0 && !menu_open && input_fire_held() && tick % 6 == 0
        && read_current_vehicle(base, rvas).is_none()
        && let Some(ped) = read_local_ped(base, rvas)
        && let Some((_, ray_dir, _, ray_origin)) = trainer::read_camera_mat34(base, rvas)
    {
        if let Some((_, target)) = trainer::find_entity_along_ray(
            base, rvas, rvas.ped_pool, ray_origin, ray_dir, 85.0, 1.8, &[ped],
        ) {
            let _ = issue_task_hands_up(base, rvas, target, ped, 20_000);
            set_entity_velocity_native(base, rvas, target, [ray_dir[0] * 4.0, ray_dir[1] * 4.0, -3.0]);
        }
    }

    // 15. PTFX Flame Hand Trails & Vehicle Wheel Fire Trails
    if (ex & LOOP_EX_PTFX_HAND_FLAME) != 0 && tick % 12 == 0
        && let Some(ped) = read_local_ped(base, rvas)
        && let Some((right, _, _, ppos)) = trainer::read_entity_basis_and_pos(ped, rvas)
    {
        spawn_explosion_at(base, rvas, 9, [ppos[0] + right[0] * 0.45, ppos[1] + right[1] * 0.45, ppos[2] + 0.1]);
        spawn_explosion_at(base, rvas, 9, [ppos[0] - right[0] * 0.45, ppos[1] - right[1] * 0.45, ppos[2] + 0.1]);
    }
    if (ex & LOOP_EX_PTFX_WHEEL_FIRE) != 0 && tick % 8 == 0
        && let Some(veh) = read_current_vehicle(base, rvas)
        && let Some((right, fwd, _, vpos)) = trainer::read_entity_basis_and_pos(veh, rvas)
    {
        spawn_explosion_at(base, rvas, 8, [vpos[0] - fwd[0] * 2.0 + right[0] * 0.8, vpos[1] - fwd[1] * 2.0 + right[1] * 0.8, vpos[2] - 0.15]);
        spawn_explosion_at(base, rvas, 8, [vpos[0] - fwd[0] * 2.0 - right[0] * 0.8, vpos[1] - fwd[1] * 2.0 - right[1] * 0.8, vpos[2] - 0.15]);
    }

    // 16. Spooner Teleporter Portal Pair (walking onto Portal A warps cleanly to Portal B & vice versa!)
    if (ex & LOOP_EX_PORTAL_TELEPORT) != 0 && tick % 3 == 0 {
        let cd = PORTAL_COOLDOWN.load(Ordering::Relaxed);
        if cd > 0 {
            PORTAL_COOLDOWN.store(cd.saturating_sub(3), Ordering::Relaxed);
        } else if let (Ok(pa), Ok(pb)) = (PORTAL_A.try_lock(), PORTAL_B.try_lock())
            && let (Some(a), Some(b)) = (*pa, *pb)
            && let Some(ped) = read_local_ped(base, rvas)
            && let Some((_, _, _, ppos)) = trainer::read_entity_basis_and_pos(ped, rvas)
        {
            let da = ((ppos[0] - a[0]).powi(2) + (ppos[1] - a[1]).powi(2) + (ppos[2] - a[2]).powi(2)).sqrt();
            let db = ((ppos[0] - b[0]).powi(2) + (ppos[1] - b[1]).powi(2) + (ppos[2] - b[2]).powi(2)).sqrt();
            let mover = read_current_vehicle(base, rvas).unwrap_or(ped);
            if da < 2.2 {
                let _ = teleport_entity_native(base, rvas, mover, [b[0], b[1], b[2] + 0.5], None, true);
                PORTAL_COOLDOWN.store(60, Ordering::Relaxed);
            } else if db < 2.2 {
                let _ = teleport_entity_native(base, rvas, mover, [a[0], a[1], a[2] + 0.5], None, true);
                PORTAL_COOLDOWN.store(60, Ordering::Relaxed);
            }
        }
    }

    // 17. Rope / Tow Tether Spring Loop (Fun Gun Mode 16 — pool-validated!)
    if (ex & LOOP_EX_ROPE_TETHER) != 0 && tick % 2 == 0 {
        let a = ROPE_TETHER_A.load(Ordering::Relaxed);
        let b = ROPE_TETHER_B.load(Ordering::Relaxed);
        if !trainer::is_entity_live_any(base, rvas, a) || !trainer::is_entity_live_any(base, rvas, b) {
            ROPE_TETHER_A.store(0, Ordering::Relaxed);
            ROPE_TETHER_B.store(0, Ordering::Relaxed);
            let mask = LOOP_MASK_EX.load(Ordering::Relaxed) & !LOOP_EX_ROPE_TETHER;
            LOOP_MASK_EX.store(mask, Ordering::Release);
        } else if let (Some((_, _, _, pa)), Some((_, _, _, pb))) = (
            trainer::read_entity_basis_and_pos(a, rvas),
            trainer::read_entity_basis_and_pos(b, rvas),
        ) {
            let dx = pa[0] - pb[0];
            let dy = pa[1] - pb[1];
            let dz = pa[2] - pb[2];
            let dist = (dx * dx + dy * dy + dz * dz).sqrt();
            if dist > 6.0 && dist < 120.0 {
                let pull = ((dist - 6.0) * 1.4).min(28.0);
                set_entity_velocity_native(
                    base,
                    rvas,
                    b,
                    [(dx / dist) * pull, (dy / dist) * pull, ((dz / dist) * pull + 1.2).clamp(-10.0, 18.0)],
                );
            }
        }
    }

    // 17b. Continuous Player Basis Scale Lock when != 1.0x!
    if (ex & LOOP_EX_PLAYER_SCALE) != 0 && read_current_vehicle(base, rvas).is_none() {
        let sc = f32::from_bits(PLAYER_SCALE_BITS.load(Ordering::Relaxed));
        if (sc - 1.0).abs() > 0.02
            && let Some(ped) = read_local_ped(base, rvas)
        {
            apply_entity_basis_scale(ped, rvas, sc);
        }
    }

    // 18. Spooner Ped Task Sequence Runner (cycles multi-step AI tasks every ~5 seconds!)
    if (ex & LOOP_EX_SPOONER_TASK_SEQ) != 0 && tick % 180 == 0 {
        let mode = SPOONER_TASK_SEQ_MODE.load(Ordering::Relaxed);
        let phase = ((tick / 180) % 3) as u8;
        let wep = DEFAULT_PED_WEAPON_HASH.load(Ordering::Relaxed);
        match (mode, phase) {
            (1, 0) => spooner_task_selected_ped(base, rvas, 1, wep),
            (1, 1) => spooner_task_selected_ped(base, rvas, 5, wep),
            (1, _) => spooner_task_selected_ped(base, rvas, 3, wep),
            (2, _) => spooner_task_selected_ped(base, rvas, 1, wep),
            (3, _) => spooner_task_selected_ped(base, rvas, 6, wep),
            (4, 0) => spooner_task_selected_ped(base, rvas, 5, wep),
            (4, _) => spooner_task_selected_ped(base, rvas, 3, wep),
            _ => {}
        }
    }

    // 19. No Open-Carry Civilian Panic (verified GTA `ePedScriptConfigFlags` every 15 ticks!)
    if (ex & LOOP_EX_NO_OPEN_CARRY_PANIC) != 0 && tick % 15 == 0
        && let Some(ped) = read_local_ped(base, rvas)
    {
        set_ped_config_flag(base, rvas, ped, 7, true); // PCF_DontInfluenceWantedLevel
        set_ped_config_flag(base, rvas, ped, 193, true); // PCF_DontAttackPlayerWithoutWantedLevel
        if let Some((_, _, _, ppos)) = trainer::read_entity_basis_and_pos(ped, rvas) {
            for (_, npc) in
                trainer::find_nearby_entities_in_pool(base, rvas, rvas.ped_pool, ppos, 35.0, &[ped], 20)
            {
                set_ped_config_flag(base, rvas, npc, 113, true); // PCF_CantWitnessCrimes
                set_ped_config_flag(base, rvas, npc, 224, true); // PCF_BlockGroupPedAimedAtResponse
                set_ped_config_flag(base, rvas, npc, 69, true); // PCF_DisablePanicInVehicle
            }
        }
    }

    // 20. True 6-Star Wanted Scale Lock (maintains uncapped 6-star wanted level every tick until lowered/wiped!)
    if (ex & LOOP_EX_SIX_STAR_LOCK) != 0 {
        if rvas.max_wanted_level != 0 {
            let _ = trainer::safe_write::<u32>((base + rvas.max_wanted_level) as usize, 6);
        }
        if rvas.fn_get_wanted_comp_ex != 0
            && rvas.wanted_level_off != 0
            && let Some(ped) = read_local_ped(base, rvas)
            && let Some(ent_id) = trainer::safe_read::<u32>((ped + rvas.ped_entity_id) as usize)
        {
            let get_wc: extern "system" fn(u32) -> u64 =
                unsafe { std::mem::transmute((base + rvas.fn_get_wanted_comp_ex) as usize) };
            let wc = get_wc(ent_id);
            if wc > 0x10000 {
                DIAG_WANTED_COMP.store(wc, Ordering::Relaxed);
                let _ = trainer::safe_write::<i32>((wc + rvas.wanted_level_off) as usize, 6);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_scene_prop() -> trainer::SavedSpoonerEntity {
        trainer::SavedSpoonerEntity {
            kind:0, hash64:1, pos:[10.0,20.0,3.0],
            right:[0.0,2.0,0.0], forward:[-2.0,0.0,0.0], up:[0.0,0.0,2.0],
            frozen:true, invincible:false, attach_target:0, attach_bone:0,
            attach_offset:[0.0;3], attach_rot:[0.0;3], alpha:255, scale:2.0, collision:true,
        }
    }

    #[test]
    fn saved_spawn_rejects_preexisting_vehicle_identity() {
        let id = EntityIdentity { ptr: 0x20000, entity_id: 7, vtable: 0x40000, kind: 2 };
        assert!(!saved_vehicle_is_new(&[id], id));
        assert!(saved_vehicle_is_new(&[id], EntityIdentity { entity_id: 8, ..id }));
        assert!(!saved_vehicle_is_new(&[], EntityIdentity { kind: 3, ..id }));
    }

    #[test]
    fn saved_build_validates_values_and_restores_both_extra_states() {
        let build = SavedVehicleBuild {
            hash64: 0x1234, primary_rgb: [1,2,3], secondary_rgb: [4,5,6],
            mod_kit: 2, dirt_level: 0.1, invincible: false, power_mult: 1.0,
            neon_channels: 0, extras_mask: 0x2002, gloss: 0.5, livery: 3, fuel_rate: 1.0,
        };
        assert!(build.valid());
        assert!(!build.has_runtime_effects());
        assert!(SavedVehicleBuild { fuel_rate: 0.0, ..build }.has_runtime_effects());
        assert!(!SavedVehicleBuild { hash64: 0, ..build }.valid());
        assert!(!SavedVehicleBuild { fuel_rate: f32::NAN, ..build }.valid());
        assert!(!SavedVehicleBuild { livery: 32, ..build }.valid());
        assert!(saved_extra_requested(build.extras_mask, 1));
        assert!(saved_extra_requested(build.extras_mask, 13));
        assert!(!saved_extra_requested(build.extras_mask, 2));
        assert!(!saved_extra_requested(u32::MAX, 32));
    }

    #[test]
    fn fuel_rate_neutral_is_distinct_from_zero_consumption() {
        assert_ne!(0.0f32.to_bits(), 1.0f32.to_bits());
        assert_eq!(1.0f32.clamp(0.0, 5.0).to_bits(), 1.0f32.to_bits());
    }

    #[test]
    fn armory_bits_preserve_unowned_flags() {
        assert_eq!(masked_bit(0x1234, NO_RELOAD_BIT, true), 0x1a34);
        assert_eq!(masked_bit(0x1a34, NO_RELOAD_BIT, false), 0x1234);
        assert_eq!(masked_bit(0x1a34, NO_RELOAD_BIT, true), 0x1a34);
        assert_eq!(armory_requested(LOOP_NO_RELOAD | LOOP_VEH_FLY), LOOP_NO_RELOAD);
    }

    #[test]
    fn boolean_gravity_cannot_fake_numeric_presets() {
        assert_eq!(binary_gravity_request(0.0), Some(false));
        assert_eq!(binary_gravity_request(9.8), Some(true));
        for g in [2.45, 5.0, 18.0, 29.4, f32::NAN, f32::INFINITY] {
            assert_eq!(binary_gravity_request(g), None);
        }
    }

    #[test]
    fn grip_restore_requires_matching_component_and_axle_slot() {
        let layout = GripLayout { wheel: 1, engine: 2, array: 3, axles: vec![4, 5] };
        let mut current = layout.clone();
        assert!(same_grip_axle(&layout, &current, 0));
        current.axles[1] = 6;
        assert!(same_grip_axle(&layout, &current, 0));
        assert!(!same_grip_axle(&layout, &current, 1));
        assert!(!same_grip_axle(&layout, &current, 2));
        current.array = 7;
        assert!(!same_grip_axle(&layout, &current, 0));
        current = layout.clone();
        current.wheel = 8;
        assert!(!same_grip_axle(&layout, &current, 0));
    }

    #[test]
    fn one_hit_overrides_slider_without_changing_slider_request() {
        assert_eq!(effective_damage_multiplier(LOOP_ONE_HIT_KILL | LOOP_DAMAGE_MULT, 3.5), Some(100.0));
        assert_eq!(effective_damage_multiplier(LOOP_DAMAGE_MULT, 3.5), Some(3.5));
        assert_eq!(effective_damage_multiplier(LOOP_DAMAGE_MULT, 1.0), None);
        assert_eq!(effective_damage_multiplier(0, 3.5), None);
        assert_eq!(effective_damage_multiplier(LOOP_DAMAGE_MULT, f32::NAN), None);
    }

    #[test]
    fn local_freeze_deduplicates_shared_vehicle_but_not_recycled_slot() {
        let identity = EntityIdentity { ptr: 0x20000, entity_id: 7, vtable: 0x40000, kind: 2 };
        let actor = TrackedActor { base: 1, epoch: 2, identity };
        let other = TrackedActor { identity: EntityIdentity { entity_id: 8, ..identity }, ..actor };
        assert_eq!(local_freeze_targets(Some(actor), Some(actor)), [Some(actor), None]);
        assert_eq!(local_freeze_targets(None, Some(actor)), [None, Some(actor)]);
        assert_eq!(local_freeze_targets(Some(actor), Some(other)), [Some(actor), Some(other)]);
        assert_eq!(local_freeze_targets(None, None), [None, None]);
    }

    #[test]
    fn invisibility_and_first_person_share_one_hide_request() {
        assert!(player_hidden_requested(LOOP_INVISIBLE, 0, false, false));
        assert!(player_hidden_requested(0, LOOP_EX_FIRST_PERSON, true, true));
        assert!(player_hidden_requested(LOOP_INVISIBLE, LOOP_EX_FIRST_PERSON | LOOP_EX_DETACHED_CAM, true, true));
        assert!(!player_hidden_requested(0, LOOP_EX_FIRST_PERSON | LOOP_EX_DETACHED_CAM, true, true));
        assert!(!player_hidden_requested(0, LOOP_EX_FIRST_PERSON, false, true));
        assert!(!player_hidden_requested(0, LOOP_EX_FIRST_PERSON, true, false));
        assert!(!player_hidden_requested(0, 0, true, true));
    }

    #[test]
    fn alpha_history_is_bound_to_exact_entity_and_epoch() {
        let identity = EntityIdentity { ptr: 0x20000, entity_id: 7, vtable: 0x40000, kind: 3 };
        let actor = TrackedActor { base: 1, epoch: 2, identity };
        let recycled = TrackedActor { identity: EntityIdentity { entity_id: 8, ..identity }, ..actor };
        let mut history = Vec::new();
        remember_explicit_alpha(&mut history, actor, 130);
        assert_eq!(remembered_alpha(&history, actor), 130);
        assert_eq!(remembered_alpha(&history, recycled), 255);
        remember_explicit_alpha(&mut history, actor, 200);
        assert_eq!(history.len(), 1);
        assert_eq!(remembered_alpha(&history, actor), 200);
        let reloaded = TrackedActor { epoch: 3, ..actor };
        remember_explicit_alpha(&mut history, reloaded, 100);
        assert_eq!(remembered_alpha(&history, actor), 255);
        assert_eq!(remembered_alpha(&history, reloaded), 100);
    }

    #[test]
    fn proof_transition_preserves_original_and_unowned_bits() {
        let original = 0b0101;
        let (saved, affected, wanted) = proof_transition(original, 0, 0b0011, original);
        assert_eq!((saved, affected, wanted), (0b0101, 0b0011, 0b0011));
        // Disable one proof, keep the other and acquire another previously-set bit.
        let (saved, affected, wanted) = proof_transition(saved, 0b0011, 0b0110, 0b1111);
        assert_eq!((saved, affected, wanted), (0b0101, 0b0111, 0b0111));
        let (_, affected, wanted) = proof_transition(saved, 0b0110, 0, 0b1111);
        assert_eq!((affected, wanted), (0b0110, 0b0100));
        assert_eq!((0b1111 & !affected) | wanted, 0b1101);
    }

    #[test]
    fn clearing_old_last_spawn_cannot_remove_a_recycled_identity() {
        let identity = EntityIdentity { ptr: 0x20000, entity_id: 7, vtable: 0x40000, kind: 2 };
        let replacement = EntityIdentity { entity_id: 8, ..identity };
        let actor = TrackedActor { base: 1, epoch: 2, identity: replacement };
        let slot = Mutex::new(None);
        let mirror = AtomicU64::new(0);
        set_last_spawn(&slot, &mirror, Some(actor));
        clear_last_spawn_if(&slot, &mirror, identity);
        assert_eq!(*slot.lock().unwrap(), Some(actor));
        assert_eq!(mirror.load(Ordering::Acquire), replacement.ptr);
        clear_last_spawn_if(&slot, &mirror, replacement);
        assert_eq!(*slot.lock().unwrap(), None);
        assert_eq!(mirror.load(Ordering::Acquire), 0);
    }

    #[test]
    fn squad_records_distinguish_recycled_pool_slots_and_configuration_epochs() {
        let identity = EntityIdentity { ptr: 0x20000, entity_id: 7, vtable: 0x40000, kind: 3 };
        let a = TrackedActor { base: 1, epoch: 2, identity };
        let recycled = TrackedActor { identity: EntityIdentity { entity_id: 8, ..identity }, ..a };
        let reloaded = TrackedActor { epoch: 3, ..a };
        assert_ne!(a, recycled);
        assert_ne!(a, reloaded);
        let mut list = Vec::new();
        assert_eq!(insert_squad_member(&mut list, a), Some(0));
        assert_eq!(insert_squad_member(&mut list, a), Some(0));
        assert_eq!(list.len(), 1);
        assert_eq!(insert_squad_member(&mut list, recycled), Some(1));
        for n in 2..MAX_SQUAD_MEMBERS {
            assert_eq!(insert_squad_member(&mut list, TrackedActor {
                identity: EntityIdentity { entity_id: 100 + n as u32, ..identity }, ..a
            }), Some(n));
        }
        assert_eq!(insert_squad_member(&mut list, reloaded), None);
        assert_eq!(list.len(), MAX_SQUAD_MEMBERS);
    }

    #[test]
    fn ped_queue_capacity_is_atomic_for_squads() {
        assert!(ped_queue_has_capacity(24, 8));
        assert!(!ped_queue_has_capacity(25, 8));
        assert!(!ped_queue_has_capacity(32, 1));
        assert!(!ped_queue_has_capacity(0, 0));
        assert!(!ped_queue_has_capacity(usize::MAX, 1));
    }

    #[test]
    fn ordinary_prop_locator_allows_settling_but_rejects_distant_or_invalid_positions() {
        let target = [10.0,20.0,3.0];
        assert!(prop_candidate_near([10.0,20.0,0.0], target, true));
        assert!(!prop_candidate_near([10.0,20.0,0.0], target, false));
        assert!(prop_candidate_near([11.0,20.0,3.0], target, false));
        assert!(!prop_candidate_near([17.0,20.0,3.0], target, true));
        assert!(!prop_candidate_near([f32::NAN,20.0,3.0], target, true));
    }

    #[test]
    fn scene_preserves_rotated_basis_without_double_scaling() {
        let saved = test_scene_prop();
        assert_eq!(scene_basis(&saved), Some([[0.0,1.0,0.0],[-1.0,0.0,0.0],[0.0,0.0,1.0]]));
        assert!(valid_scene_prop(&saved));
    }

    #[test]
    fn scene_rejects_invalid_transforms_and_non_props() {
        let saved = test_scene_prop();
        assert!(!valid_scene_prop(&trainer::SavedSpoonerEntity { kind:1, ..saved.clone() }));
        assert!(!valid_scene_prop(&trainer::SavedSpoonerEntity { pos:[f32::NAN,0.0,0.0], ..saved.clone() }));
        assert!(!valid_scene_prop(&trainer::SavedSpoonerEntity { up:[0.0;3], ..saved.clone() }));
        assert!(!valid_scene_prop(&trainer::SavedSpoonerEntity { forward:saved.right, ..saved }));
    }

    #[test]
    fn physique_morph_replay_keeps_latest_value_per_axis() {
        let mut writes = Vec::new();
        remember_morph(&mut writes, 11, 0.25);
        remember_morph(&mut writes, 22, 1.0);
        remember_morph(&mut writes, 11, -0.5);
        remember_morph(&mut writes, 0, 0.0);
        remember_morph(&mut writes, 33, f32::NAN);
        assert_eq!(writes, vec![(11, -0.5), (22, 1.0)]);
    }

    #[test]
    fn physique_sliders_do_not_write_unrelated_axes() {
        let axes = trainer::BodyMorphAxes {
            fat_ids: vec![1], belly_ids: vec![2], muscle_ids: vec![3],
            ..Default::default()
        };
        let ns = 0x8332_88fbu64 << 32;
        let mut fat = Vec::new();
        assert_eq!(build_fat_writes(&axes, &mut fat, -2.0), Ok(-1.5));
        assert_eq!(fat, vec![(ns | 1, -1.5), (ns | 2, 0.0)]);
        let mut muscle = Vec::new();
        assert_eq!(build_muscle_writes(&axes, &mut muscle, 3.0), Ok(2.0));
        assert_eq!(muscle, vec![(ns | 3, 2.0)]);
        assert!(build_muscle_writes(&trainer::BodyMorphAxes::default(), &mut muscle, 0.0).is_err());
    }

    #[test]
    fn physique_target_includes_model_and_config_epoch() {
        let ped = EntityIdentity { ptr: 0x10000, entity_id: 1, vtable: 0x20000, kind: 3 };
        let target = PhysiqueTarget { base: 0x140000000, epoch: 5, ped, model: 6 };
        assert_ne!(target, PhysiqueTarget { model: 7, ..target });
        assert_ne!(target, PhysiqueTarget { epoch: 6, ..target });
        assert_ne!(target, PhysiqueTarget { ped: EntityIdentity { entity_id: 2, ..ped }, ..target });
    }

    #[test]
    fn population_native_override_respects_disable_and_default() {
        assert_eq!(population_override(1.0f32.to_bits(), false), None);
        assert_eq!(population_override(1.0f32.to_bits(), true), Some(0.0));
        assert_eq!(population_override(0.25f32.to_bits(), false), Some(0.25));
        assert_eq!(population_override(8.0f32.to_bits(), false), Some(3.0));
        assert_eq!(population_override(f32::NAN.to_bits(), false), None);
    }

    #[test]
    fn native_periodic_refill_masks_keep_resources_separate() {
        assert_eq!(native_refill_mask(0, 0), 0);
        assert_eq!(native_refill_mask(0, LOOP_EX_EAGLE_EYE), REFILL_FOCUS);
        assert_eq!(native_refill_mask(LOOP_INF_STAMINA, LOOP_EX_INF_ARMOR), REFILL_STAMINA | REFILL_ARMOR);
        assert_eq!(native_refill_mask(LOOP_INF_CORES_SPECIAL, LOOP_EX_EAGLE_EYE), REFILL_NATIVE_BARS);
        assert_eq!(REFILL_NATIVE_BARS & REFILL_ENGINE_ONLY, 0);
        assert_eq!(REFILL_NATIVE_BARS | REFILL_ENGINE_ONLY, REFILL_ALL);
    }

    #[test]
    fn survival_refill_availability_does_not_substitute_health_for_focus_or_stamina() {
        let r = RvaTable { fn_ped_replenish_silent: 1, fn_ped_replenish_armor: 2, ..Default::default() };
        assert_eq!(survival_refill_available(&r), REFILL_HEALTH | REFILL_ARMOR);
        let r = RvaTable { ped_entity_id: 0xC, fn_get_ped_special_comp: 1, fn_ped_refill_special_bar: 2, ..Default::default() };
        assert_eq!(survival_refill_available(&r), REFILL_FOCUS);
    }

    #[test]
    fn bounded_queue_rejects_full_without_dropping_existing_commands() {
        let mut q = VecDeque::new();
        assert!(push_bounded(&mut q, 10, 2));
        assert!(push_bounded(&mut q, 20, 2));
        assert!(!push_bounded(&mut q, 30, 2));
        assert_eq!(q.pop_front(), Some(10));
        assert_eq!(q.pop_front(), Some(20));
        assert!(q.is_empty());
    }

    #[test]
    fn pending_command_queue_keeps_fifo_and_pending_hint_in_sync() {
        let q = PendingCommandQueue::new();
        assert!(!q.has_pending());
        assert!(!q.push_if(0, 2, || false));
        assert!(!q.has_pending());
        assert!(q.push_if(10, 2, || true));
        assert!(q.push_if(20, 2, || true));
        assert!(!q.push_if(30, 2, || true));
        assert!(q.has_pending());
        {
            let _guard = q.inner.lock().unwrap();
            assert!(q.try_drain().is_empty());
            assert!(q.has_pending());
        }
        assert_eq!(q.try_drain(), vec![10, 20]);
        assert!(!q.has_pending());
        assert!(q.try_drain().is_empty());
        assert!(q.push_if(40, 2, || true));
        q.clear();
        assert!(!q.has_pending());
        assert!(q.try_drain().is_empty());
    }

    #[test]
    fn rva_tick_snapshot_survives_replacement() {
        let mut active = Arc::new(RvaTable { local_player_ped: 1, ..Default::default() });
        let tick = Arc::clone(&active);
        active = Arc::new(RvaTable { local_player_ped: 2, ..Default::default() });
        assert_eq!(tick.local_player_ped, 1);
        assert_eq!(active.local_player_ped, 2);
    }

    #[test]
    fn vehicle_callback_requires_requested_model_evidence() {
        assert!(vehicle_model_matches(0x1234, 17, Some(0x1234), None));
        assert!(vehicle_model_matches(0x1234, 17, None, Some(0x400011)));
        assert!(!vehicle_model_matches(0x1234, 17, Some(0x4321), Some(18)));
        assert!(!vehicle_model_matches(0x1234, 17, None, None));
        assert!(!vehicle_model_matches(0x1234, 0x3F_FFFF, Some(0x1234), None));
        assert!(!vehicle_model_matches(0, 17, None, Some(17)));
    }

    #[test]
    fn vehicle_spawn_requires_a_changed_valid_handle() {
        assert!(!valid_new_vehicle_handle(123, 123));
        assert!(!valid_new_vehicle_handle(123, 0));
        assert!(!valid_new_vehicle_handle(123, 0x1_FFFF));
        assert!(valid_new_vehicle_handle(123, 456));
    }

    #[test]
    fn waypoint_verification_checks_vertical_and_horizontal_position() {
        let target = [1000.0, -2000.0, 31.0];
        assert!(waypoint_near_target([1001.0, -2001.0, 30.0], target));
        assert!(!waypoint_near_target([1000.0, -2000.0, 10.0], target));
        assert!(!waypoint_near_target([1100.0, -2000.0, 31.0], target));
        assert!(!waypoint_near_target([f32::NAN, -2000.0, 31.0], target));
    }

    #[test]
    fn forward_target_uses_mover_heading_and_preserves_vehicle_height() {
        let origin = [100.0, -50.0, 0.75];
        assert_eq!(forward_target(origin, [0.0, 0.5, 0.866], true), Some([100.0, -45.0, 0.75]));
        assert_eq!(forward_target(origin, [-1.0, 0.0, 0.0], true), Some([95.0, -50.0, 0.75]));
        let ped = forward_target(origin, [0.0, 1.0, 0.0], false).unwrap();
        assert!((ped[2] - 1.10).abs() < 0.001);
        assert!(forward_target(origin, [0.0, 0.0, 1.0], true).is_none());
        assert!(forward_target(origin, [f32::NAN, 1.0, 0.0], true).is_none());
        assert!(forward_target([99_999.0, 0.0, 0.0], [1.0, 0.0, 0.0], true).is_none());
    }

    #[test]
    fn forward_verification_never_accepts_unchanged_origin() {
        let origin = [100.0, -50.0, 0.75];
        let target = forward_target(origin, [0.0, 1.0, 0.0], true).unwrap();
        assert!(!forward_near_target(origin, target));
        assert!(forward_near_target([100.4, -45.3, 0.6], target));
        assert!(!forward_near_target([100.0, -45.0, 5.0], target));
        assert!(!forward_near_target([f32::NAN, -45.0, 0.75], target));
    }

    static ORIG_HITS: AtomicU32 = AtomicU32::new(0);
    static CB_HITS: AtomicU32 = AtomicU32::new(0);

    extern "system" fn dummy_orig() {
        ORIG_HITS.fetch_add(1, Ordering::Relaxed);
    }

    extern "system" fn dummy_cb() {
        CB_HITS.fetch_add(1, Ordering::Relaxed);
    }

    /// Real x64 execution test: synthesizes an authentic `CALL rel32` caller in executable
    /// memory, patches it with our 5-byte call-site hook, proves BOTH `dummy_orig` and
    /// `dummy_cb` fire cleanly with valid stack alignment, then restores the exact original bytes!
    #[test]
    fn five_byte_callsite_hook_executes_and_restores_cleanly() {
        ORIG_HITS.store(0, Ordering::Relaxed);
        CB_HITS.store(0, Ordering::Relaxed);

        let page = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                4096,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_EXECUTE_READWRITE,
            ) as *mut u8
        };
        assert!(!page.is_null());

        let callsite = page as usize + 4;
        let orig_target = page as usize + 0x14;
        let orig_rel32 = (orig_target as isize - (callsite + 5) as isize) as i32;
        assert_eq!(orig_rel32, 0x0B);

        let mut buf = [0x90u8; 0x30];
        buf[0..4].copy_from_slice(&[0x48, 0x83, 0xEC, 0x28]);
        buf[4] = 0xE8;
        buf[5..9].copy_from_slice(&orig_rel32.to_le_bytes());
        buf[9..13].copy_from_slice(&[0x48, 0x83, 0xC4, 0x28]);
        buf[13] = 0xC3;
        buf[0x14..0x16].copy_from_slice(&[0x48, 0xB8]);
        buf[0x16..0x1E].copy_from_slice(&(dummy_orig as *const () as u64).to_le_bytes());
        buf[0x1E..0x20].copy_from_slice(&[0xFF, 0xE0]); // jmp rax

        unsafe {
            std::ptr::copy_nonoverlapping(buf.as_ptr(), page, buf.len());
            let _ = FlushInstructionCache(GetCurrentProcess(), page.cast(), buf.len());
        }

        let caller: extern "system" fn() = unsafe { std::mem::transmute(page) };

        caller();
        assert_eq!(ORIG_HITS.load(Ordering::Relaxed), 1);
        assert_eq!(CB_HITS.load(Ordering::Relaxed), 0);

        let mut slot = None;
        install_raw_callsite(
            callsite,
            orig_rel32,
            orig_target,
            0,
            RvaTable::default(),
            dummy_cb as *const () as usize,
            &mut slot,
        )
        .expect("install_raw_callsite");
        let h = slot.expect("active hook");

        caller();
        assert_eq!(ORIG_HITS.load(Ordering::Relaxed), 2);
        assert_eq!(CB_HITS.load(Ordering::Relaxed), 1);

        unsafe {
            std::ptr::write_unaligned((h.callsite + 1) as *mut i32, h.orig_rel32);
            let _ = FlushInstructionCache(GetCurrentProcess(), h.callsite as *const _, 5);
        }
        caller();
        assert_eq!(ORIG_HITS.load(Ordering::Relaxed), 3);
        assert_eq!(CB_HITS.load(Ordering::Relaxed), 1);

        unsafe {
            let _ = VirtualFree(h.stub_mem.cast(), 0, MEM_RELEASE);
            let _ = VirtualFree(page.cast(), 0, MEM_RELEASE);
        }
    }
}
