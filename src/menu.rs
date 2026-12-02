//! Complete Menyoo DX12 — Universal DirectX 12 Overlay menu tree, submenu stack,
//! rainbow fader, bottom-left feed notifications, and live Host runtime bridge.
//!
//! Menu layout, navigation rules (`MENU_MAXOP = 14`, `MENU_SCROLLOP = 8`,
//! `MENU_BETOP = 6`, `LOOCsub`, auto-skip breaks, wrap-around scrolling), and
//! option taxonomy follow MAFINS's original MenyooSP (GPL-3.0).

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use super::config::{
    FREECAM_CYCLE_KEYS, MenuFont, MenyooConfig, OPEN_KEYS, PRESET_COLOURS, Rgba, THEMES,
    resolve_stuff_dir, vk_name,
};
use super::hook::{self, MainThreadCmd};
use super::postfx::PostFxParams;
use super::previews::{
    PreviewKind, PreviewSpec, slugify, vehicle_category_slug, weapon_category_slug,
    weather_category_slug,
};
use super::sound::{self, MenuSound};
use super::trainer::{
    self, CheatVehicleEntry, MemScanner, OutfitCatalogEntry, PedCatalogEntry, PropCatalogEntry,
    RvaTable, ScanFilter, ScanType, WEAPON_CATEGORIES, WeaponAttachmentEntry, WeaponCatalogEntry,
    WeatherCatalogEntry, WorldTelemetry,
};

/// Original MenyooSP viewport scroll constants (`Menu.h` lines 45-47).
pub const MENU_SCROLLOP: usize = 8;
pub const MENU_BETOP: usize = 6;
pub const MENU_MAXOP: usize = 14;

/// Global live controls read on hot paths by `ambient.rs`, `host.rs`, `perfmon.rs`,
/// `gameinput.rs`, and `pc_kbm.rs` with zero lock contention.
pub struct LiveBridge {
    /// True while Menyoo is open (tells `gameinput.rs` to suppress menu keys/buttons).
    pub menu_open: AtomicBool,
    /// Active open/close virtual key (`VK_F8` = 0x77 by default).
    pub open_vk: AtomicU32,
    /// Ambient lighting override active.
    pub ambient_override: AtomicBool,
    pub ambient_level_bits: AtomicU32,
    pub ambient_r_bits: AtomicU32,
    pub ambient_g_bits: AtomicU32,
    pub ambient_b_bits: AtomicU32,
    pub ssao_strength_bits: AtomicU32,
    pub ssao_radius_bits: AtomicU32,
    pub ambient_hemi: AtomicBool,
    pub emp_blackout: AtomicBool,

    /// Live PC KB+M & Controller input hooks.
    pub kbm_override: AtomicBool,
    pub mouse_sens_bits: AtomicU32,
    pub mouse_deadzone_bits: AtomicU32,
    pub mouse_invert_y: AtomicBool,
    pub disable_rumble: AtomicBool,
    pub test_rumble_ticks: AtomicU32,
    pub auto_sprint: AtomicBool,
    pub auto_drive: AtomicBool,
    pub rapid_fire: AtomicBool,
    pub rapid_fire_hz: AtomicU32,
    pub toggle_mouse_look_req: AtomicBool,

    /// Live PerfMon visibility override (0 = env default, 1 = force on, 2 = force off).
    pub perfmon_mode: AtomicU32,
    /// Live FPS cap (0 = uncapped, else 30/45/60/90/120).
    pub fps_cap: AtomicU32,
    /// Title PE base address (set from `run.rs`) for live Engine Inspector.
    pub title_image_base: AtomicU64,
    /// Title total presented frame counter.
    pub frame_count: AtomicU64,
    /// Connected gamepad flag & live button bitmask (updated by `gameinput.rs`).
    pub pad_connected: AtomicBool,
    pub pad_buttons: AtomicU32,
    /// Live XInput analog triggers (`0..=255`) & left-stick axes (`f32::to_bits`, `-1.0..=1.0`).
    pub pad_lt_u8: AtomicU32,
    pub pad_rt_u8: AtomicU32,
    pub pad_lx_bits: AtomicU32,
    pub pad_ly_bits: AtomicU32,
    /// Pending frame capture request from Menyoo.
    pub capture_requested: AtomicBool,
    /// Lock-free visibility bit (`0.00 ms` bypass in `host.rs` when false!).
    pub overlay_active: AtomicBool,
    /// Vision Hax preset, strength & color grading for D3D12 HLSL post-FX pass.
    pub vision_preset: AtomicUsize,
    pub vision_strength_bits: AtomicU32,
    pub postfx_exposure_bits: AtomicU32,
    pub postfx_contrast_bits: AtomicU32,
    pub postfx_saturation_bits: AtomicU32,
    /// Live `QueryPerformanceCounter` Game Speed & Bullet Time on Aim hooks.
    pub timescale_engaged: AtomicBool,
    pub timescale_bits: AtomicU32,
    pub bullet_time_on_aim: AtomicBool,
    pub bullet_time_scale_bits: AtomicU32,
    pub aim_held: AtomicBool,
    /// Customizable FreeCam / No-Clip Win32 VK codes (0 = unbound).
    pub fc_fwd_vk: AtomicU32,
    pub fc_back_vk: AtomicU32,
    pub fc_left_vk: AtomicU32,
    pub fc_right_vk: AtomicU32,
    pub fc_up_vk: AtomicU32,
    pub fc_down_vk: AtomicU32,
    pub fc_turbo_vk: AtomicU32,
    pub fc_toggle_vk: AtomicU32,
    /// True while `<Press Key...>` FreeCam rebind capture is active (swallows all keys from game!).
    pub awaiting_rebind: AtomicBool,
}

impl LiveBridge {
    pub const fn new() -> Self {
        Self {
            menu_open: AtomicBool::new(false),
            open_vk: AtomicU32::new(0x76), // VK_F7
            ambient_override: AtomicBool::new(false),
            ambient_level_bits: AtomicU32::new(0.22f32.to_bits()),
            ambient_r_bits: AtomicU32::new(0.84f32.to_bits()),
            ambient_g_bits: AtomicU32::new(0.90f32.to_bits()),
            ambient_b_bits: AtomicU32::new(1.00f32.to_bits()),
            ssao_strength_bits: AtomicU32::new(1.10f32.to_bits()),
            ssao_radius_bits: AtomicU32::new(0.70f32.to_bits()),
            ambient_hemi: AtomicBool::new(true),
            emp_blackout: AtomicBool::new(false),
            kbm_override: AtomicBool::new(false),
            mouse_sens_bits: AtomicU32::new(1.0f32.to_bits()),
            mouse_deadzone_bits: AtomicU32::new(0.22f32.to_bits()),
            mouse_invert_y: AtomicBool::new(false),
            disable_rumble: AtomicBool::new(false),
            test_rumble_ticks: AtomicU32::new(0),
            auto_sprint: AtomicBool::new(false),
            auto_drive: AtomicBool::new(false),
            rapid_fire: AtomicBool::new(false),
            rapid_fire_hz: AtomicU32::new(12),
            toggle_mouse_look_req: AtomicBool::new(false),
            perfmon_mode: AtomicU32::new(0),
            fps_cap: AtomicU32::new(0),
            title_image_base: AtomicU64::new(0),
            frame_count: AtomicU64::new(0),
            pad_connected: AtomicBool::new(false),
            pad_buttons: AtomicU32::new(0),
            pad_lt_u8: AtomicU32::new(0),
            pad_rt_u8: AtomicU32::new(0),
            pad_lx_bits: AtomicU32::new(0.0f32.to_bits()),
            pad_ly_bits: AtomicU32::new(0.0f32.to_bits()),
            capture_requested: AtomicBool::new(false),
            overlay_active: AtomicBool::new(true),
            vision_preset: AtomicUsize::new(0),
            vision_strength_bits: AtomicU32::new(0.75f32.to_bits()),
            postfx_exposure_bits: AtomicU32::new(0.0f32.to_bits()),
            postfx_contrast_bits: AtomicU32::new(1.0f32.to_bits()),
            postfx_saturation_bits: AtomicU32::new(1.0f32.to_bits()),
            timescale_engaged: AtomicBool::new(false),
            timescale_bits: AtomicU32::new(1.0f32.to_bits()),
            bullet_time_on_aim: AtomicBool::new(false),
            bullet_time_scale_bits: AtomicU32::new(0.35f32.to_bits()),
            aim_held: AtomicBool::new(false),
            fc_fwd_vk: AtomicU32::new(0x57),
            fc_back_vk: AtomicU32::new(0x53),
            fc_left_vk: AtomicU32::new(0x41),
            fc_right_vk: AtomicU32::new(0x44),
            fc_up_vk: AtomicU32::new(0x20),
            fc_down_vk: AtomicU32::new(0x11),
            fc_turbo_vk: AtomicU32::new(0x10),
            fc_toggle_vk: AtomicU32::new(0x00),
            awaiting_rebind: AtomicBool::new(false),
        }
    }
}

pub static BRIDGE: LiveBridge = LiveBridge::new();

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubmenuId {
    MainMenu,
    Players,
    PlayerOptions,
    SurvivalCores,
    FitnessStats,
    StaminaModifiers,
    CashEditor,
    WardrobeOutfits,
    PlayerModelChanger,
    PlayerBodyPhysique,
    PlayerAnimations,
    PlayerProofs,
    PedSpawner,
    PlayerControls,
    VehicleOptions,
    VehicleTechSystems,
    VehicleSpawner,
    VehicleCustoms,
    VehicleExtras,
    VehicleDoors,
    SavedVehicles,
    TeleportOptions,
    TeleportMetro,
    TeleportCustomCoords,
    TeleportFavourites,
    WeaponOptions,
    WeaponAttachments,
    WeatherLighting,
    WeatherTint,
    TimeOptions,
    ObjectSpooner,
    SpoonerDatabase,
    SpoonerSettings,
    SpoonerScenes,
    MiscOptions,
    StudioPresets,
    VisionHax,
    HudOptions,
    EngineTools,
    MemoryScanner,
    RvaInspector,
    Settings,
    SettingsThemes,
    SettingsColours,
    SettingsColourEdit(ColourTarget),
    SettingsFonts,
    SettingsFontEdit(FontTarget),
    SettingsMenuPos,
    SettingsSound,
    SettingsFreeCamBinds,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColourTarget {
    TitleBox,
    Background,
    TitleText,
    OptionText,
    SelectedText,
    OptionBreaks,
    OptionCount,
    SelectionBox,
    Accent,
}

impl ColourTarget {
    pub const fn title(self) -> &'static str {
        match self {
            Self::TitleBox => "Title Box",
            Self::Background => "Background",
            Self::TitleText => "Title Text",
            Self::OptionText => "Option Text",
            Self::SelectedText => "Selected Text",
            Self::OptionBreaks => "Option Breaks",
            Self::OptionCount => "Option Count",
            Self::SelectionBox => "Selection Box",
            Self::Accent => "Sandbox Engine Accent",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FontTarget {
    Title,
    Options,
    Selection,
    Breaks,
}

impl FontTarget {
    pub const fn title(self) -> &'static str {
        match self {
            Self::Title => "Title Font",
            Self::Options => "Options Font",
            Self::Selection => "Selected Font",
            Self::Breaks => "Breaks Font",
        }
    }
}

/// Visual kind rendered on the right side of a menu option row.
#[derive(Clone, Debug)]
pub enum ItemRight {
    None,
    SubmenuArrow,
    /// Menyoo's iconic circular green/red `rankglobe_21x21_colour` ON/OFF dot!
    ToggleGlobe(bool),
    /// Checkmark / blank box (`TICKOL::TICK` / `TICKOL::BOXTICK`).
    Tick(bool),
    /// `< value >` adjustable slider/number or texter.
    Slider { text: String, adjustable: bool },
    /// Static right-aligned status tag.
    Tag(String),
}

/// Kind of in-menu keyboard text input modal (`TextPrompt`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextPromptKind {
    VehicleSearch,
    WeaponSearch,
    PropSearch,
    PedSearch,
    SpawnHash64,
    SpoonerPropHash64,
    CustomCoords,
    FavouriteName,
    SaveCustomTheme,
    SaveCustomVehicle,
    SaveSpoonerScene,
    SaveOutfit,
    CustomPlate,
    ApplyOutfitById,
    SkinSearch,
    CustomSkinHash,
}

#[derive(Clone, Debug)]
pub struct TextPrompt {
    pub kind: TextPromptKind,
    pub title: String,
    pub hint: String,
    pub buffer: String,
}

const CASH_AMOUNTS: [i64; 5] = [100, 1_000, 10_000, 100_000, 1_000_000];

/// Action identifier executed when the user presses Select / Left / Right.
#[derive(Clone, Copy, Debug)]
pub enum Action {
    None,
    OpenSub(SubmenuId),
    OpenTextPrompt(TextPromptKind),
    // Player & Input
    ReplenishPlayer,
    TogglePlayerInvincible,
    TogglePlayerInvisible,
    ToggleNoRagdoll,
    ToggleSeatbelt,
    ToggleSuperRun,
    ToggleSuperJump,
    ToggleNeverWanted,
    AdjustWantedLevel,
    ToggleAutoClean,
    ToggleIgnored,
    ToggleFreeCam,
    AdjustNoclipSpeed,
    ToggleBuiltInCheatFlag(usize),
    TogglePlayerProof(u32),
    ToggleInfStamina,
    AdjustStaminaMultiplier { recharge: bool },
    ForcePlayerSkyfall,
    RandomizeWardrobe,
    CycleCashAmount,
    RefreshCashBalances,
    AdjustWardrobeSeed,
    ApplyWardrobeSeed,
    LoadSavedOutfit(usize),
    ScanLivePeds,
    ClearPedSearch,
    SpawnLivePed { idx: usize, bodyguard: bool },
    ToggleBodyguardFollow,
    ClearBodyguards,
    ToggleMouseLookLive,
    AdjustMouseSens,
    AdjustMouseDeadzone,
    ToggleMouseInvertY,
    ToggleAutoSprint,
    ToggleDisableRumble,
    TestRumble,
    // Vehicle
    SpawnVehicle(usize),
    SpawnBuiltInVehicle(usize),
    SpawnLiveVehicle(usize),
    ScanLiveVehicles,
    CycleVehicleCategory,
    ToggleKeepSpawnedVehicles,
    ToggleSpawnInsideVehicle,
    WarpIntoLastVehicle,
    ClearVehicleSearch,
    VehicleRepair,
    FlipVehicleUpright,
    DeleteCurrentVehicle,
    ToggleVehicleEngine,
    VehicleDoorsAll(u8),
    VehicleDoorSingle(u8, i32),
    ToggleVehInvincible,
    ToggleVehAutoRepair,
    ToggleVehRainbow,
    ToggleVehHornBoost,
    ToggleVehFly,
    ToggleVehWeapons,
    AdjustVehPowerMult,
    ToggleAutoDrive,
    AdjustVehCustomR,
    AdjustVehCustomG,
    AdjustVehCustomB,
    ApplyVehPaintPreset(usize),
    AdjustVehSecR,
    AdjustVehSecG,
    AdjustVehSecB,
    ApplyVehSecPreset(usize),
    ToggleVehNeon,
    AdjustVehNeonR,
    AdjustVehNeonG,
    AdjustVehNeonB,
    ApplyVehNeonPreset(usize),
    AdjustVehDirtLevel,
    AdjustVehModKit,
    MaxUpgradeVehicle,
    LoadSavedVehicle(usize),
    ReleaseSavedVehicleEffects,
    // Teleport
    TeleportForward,
    TeleportWaypoint,
    TeleportNearestVehicle,
    TeleportPreset(usize),
    AdjustCoordX,
    AdjustCoordY,
    AdjustCoordZ,
    ApplyCustomCoords,
    GrabLiveCoords,
    SaveFavouriteCoord,
    ApplyFavouriteCoord(usize),
    // Weapon
    GiveTacticalLoadout,
    GiveAllWeapons,
    RemoveAllWeapons,
    RefillAllAmmo,
    ScanLiveWeapons,
    CycleWeaponCategory,
    ClearWeaponSearch,
    GiveLiveWeapon(usize),
    CycleFunGunMode,
    ToggleInfAmmo,
    ToggleNoReload,
    ToggleExplosiveBullets,
    ToggleFireAmmo,
    ToggleExplosiveMelee,
    ToggleOneHitKill,
    AdjustWeaponDamage,
    ToggleRapidFire,
    AdjustRapidFireHz,
    // Weather & Lighting (LIVE!)
    ApplyLightingPreset(usize),
    AdjustAmbientLevel,
    AdjustAmbientR,
    AdjustAmbientG,
    AdjustAmbientB,
    ApplyAmbientTintPreset(usize),
    AdjustSsaoStrength,
    AdjustSsaoRadius,
    ToggleAmbientHemi,
    ToggleEmpBlackout,
    ResetLighting,
    ScanLiveWeathers,
    ApplyLiveWeather(usize),
    AdjustEngineWeatherId,
    ToggleEngineWeatherLock,
    ApplyEngineWeatherNow,
    CycleEngineWeatherLive,
    // Time & Game Speed (LIVE!)
    AdjustTimeHour,
    AdjustTimeMinute,
    ApplyTimePreset(i32, i32),
    CycleDayCycleSpeed,
    TogglePauseClock,
    ToggleSyncClock,
    AdjustGameSpeed,
    ToggleBulletTimeOnAim,
    AdjustBulletTimeScale,
    ResetGameSpeed,
    // Object Spooner
    ToggleSpoonerMode,
    ScanLiveProps,
    ClearPropSearch,
    SpoonerSpawn(usize),
    SpoonerSpawnLiveProp(usize),
    SpoonerTrackLastVehicle,
    SpoonerGrabNearest,
    SpoonerGrabAimed,
    SpoonerSelectProp,
    SpoonerNudgeX,
    SpoonerNudgeY,
    SpoonerNudgeZ,
    SpoonerRotateYaw,
    SpoonerRotatePitch,
    SpoonerRotateRoll,
    SpoonerCloneSelected,
    SpoonerToggleAttach,
    SpoonerToggleFreeze,
    SpoonerToggleGod,
    SpoonerDeleteSelected,
    SpoonerClearAll,
    LoadSpoonerScene(usize),
    ToggleSpoonerDynamic,
    ToggleSpoonerInvincible,
    ToggleSpoonerBox,
    // Misc / World / Vision / HUD / Engine / Memory Scanner (LIVE!)
    ToggleMoonGravity,
    AdjustWorldGravity,
    ResetWorldGravity,
    ClearNearbyVehicles,
    ClearNearbyPeds,
    ClearNearbyProps,
    ClearAreaAll,
    ExplodeNearbyVehicles,
    LaunchNearbyPeds,
    TriggerExplosionAhead,
    SelectVisionPreset(usize),
    AdjustVisionStrength,
    AdjustVisionExposure,
    AdjustVisionContrast,
    AdjustVisionSaturation,
    ResetVisionGrading,
    ToggleDisplayFps,
    ToggleDisplayTelemetry,
    CyclePerfmonWindow,
    ToggleDisplayClock,
    ToggleAnalogueClock,
    ToggleDisplaySpeedo,
    ToggleSpeedoKph,
    ToggleCompass,
    ToggleDisplayXyzh,
    ToggleClock24h,
    ToggleCinematicBars,
    CycleCrosshair,
    ToggleShowNotifications,
    ToggleShowInstructional,
    ToggleShowDescriptionBar,
    // Funny DirectX 12 / Metro Quirks
    QuirkTrailer1Mode,
    QuirkVice1986Mode,
    QuirkToggleGeoFence,
    QuirkToggleDelayBadge,
    QuirkPanicButton,
    QuirkToggleGatorVision,
    QuirkMetroManHeadline,
    QuirkF8MuscleMemory,
    TriggerShaderCapture,
    SaveOverlayScreenshot,
    RebindFreeCam(u8),
    ApplyFreeCamPreset(u8),
    ResetFreeCamBinds,
    ToggleFirstPerson,
    ToggleFpHidePed,
    AdjustFpEyeZ,
    AdjustFpFwdOff,
    AdjustFpFov,
    CycleFpVehMode,
    ResetFirstPersonSettings,
    ToggleDetachedCam,
    TeleportPlayerToPhotoCam,
    ToggleMayhemTraffic,
    LaunchLookedAtVehicle,
    ExplodeLookedAtVehicle,
    StealNearestVehicle,
    HulkGroundSlamNow,
    ToggleHulkSlamLoop,
    ToggleGrapplePull,
    OrbitalStrikeAtCrosshair,
    ToggleFreezeWorldPhoto,
    CycleFpsCap,
    HotReloadAll,
    ToggleMainHook,
    UnlockBuiltinCheats,
    ScanCycleType,
    ScanAdjustTarget,
    ScanFirst,
    ScanRefine(ScanFilter),
    ScanWriteHit(usize),
    ScanClear,
    ToggleDecreasePeds,
    ToggleDecreaseVehs,
    AdjustPedDensity,
    AdjustVehDensity,
    ToggleJumpAround,
    ToggleMeteorShower,
    // Schema v8.0 Survival & Cores, Vehicle Fuel/Lights/Mods & Weapon Maintenance
    ReplenishAllCores,
    RefillSurvival(u8),
    FitnessNative(crate::native_fitness::FitnessAction),
    ToggleInfArmor,
    CleanPedDamage,
    ClearBountyAndHeat,
    ToggleInfCoresSpecial,
    ToggleNoWitnesses,
    ToggleOneShotNpcs,
    ToggleNeverDrown,
    ToggleBulletproofInVeh,
    TogglePedConfigFlag(u32),
    RefillVehicleFuel,
    ToggleVehInfFuel,
    SuperWashVehicle,
    ToggleVehHeadlights,
    ToggleVehHighBeams,
    ToggleVehAuxLights,
    ToggleVehSiren,
    AdjustVehLightMult,
    AdjustVehLightMode,
    ToggleVehModBit(u32),
    AdjustVehSmokeR,
    AdjustVehSmokeG,
    AdjustVehSmokeB,
    ToggleVehCarJump,
    ToggleVehSuperBrake,
    ToggleVehStickyTires,
    VehicleHopNow,
    VehicleInstantStop,
    ToggleNoWepDegradation,
    CleanActiveWeapon,
    ToggleFastReloadFlag,
    CycleWeaponAmmoType,
    // Schema v9.0 Full Menyoo Remake: Armed Defenders/Attackers, Gang Wars, Vehicle Wheel/Stunts, World Chaos & Spooner DB
    CyclePedSpawnRole,
    CyclePedWeapon,
    TogglePedSpawnInvincible,
    SpawnArmedDefender,
    SpawnArmedAttacker,
    SpawnGangWar3v3,
    ClonePlayerPed(u8),
    CommandDefenders(u8),
    ArmAllBodyguards,
    ClearAttackers,
    TogglePedRiot,
    ForcePlayerRagdoll,
    ClearPlayerTasks,
    ToggleVehInvisible,
    ToggleVehFrozen,
    ToggleVehRainbowNeon,
    ToggleVehAutoFlip,
    ToggleVehBulletproofTires,
    ToggleVehDriftMode,
    AdjustVehGripMult,
    VehicleStunt(u8),
    ForcePushShockwave,
    ToggleBlackHole,
    FreezeNearbyVehicles(bool),
    FreezeNearbyPeds(bool),
    LaunchNearbyVehicles,
    MakeNearbyPedsSurrender,
    SpoonerSelectIndex(usize),
    SpoonerTeleportToSelected,
    SpoonerBringSelected,
    SpoonerTaskSelectedPed(u8),
    SpoonerAdjustAttachX,
    SpoonerAdjustAttachY,
    SpoonerAdjustAttachZ,
    // Schema v10.0 Complete MenyooSP + Sandbox Engine Parity actions
    UseNearestScenario,
    ToggleDrunkMode,
    ToggleSuperSwim,
    SpawnEscortConvoy,
    AutoPilotDriveToWaypoint,
    AutoPilotDriveWander,
    AutoPilotStop,
    AdjustAutoPilotSpeed,
    CycleAutoPilotStyle,
    ToggleVehDriveOnWater,
    AdjustWaterPlaneZ,
    ToggleVehSuperDownforce,
    ToggleVehRampPlow,
    AdjustVehGloss,
    AdjustVehLivery,
    AdjustVehFuelRate,
    ToggleAimbot,
    ToggleWeaponFlashlight,
    ToggleAntiGravTraffic,
    ToggleRainbowTraffic,
    SpoonerCycleAttachTarget,
    SpoonerAdjustAttachPitch,
    SpoonerAdjustAttachRoll,
    SpoonerAdjustAttachYaw,
    SpoonerResetAttachTransform,
    // Schema v11.0 Complete Master Edition actions
    WipeAllCrimeHeat,
    ToggleCctvStealthShield,
    ToggleNoOpenCarryPanic,
    ToggleBreatheFire,
    ToggleGhostRider,
    TogglePlayerForcefield,
    AdjustPlayerScale,
    AdjustPlayerAlpha,
    IgniteSelfOrNearby(bool),
    SkyLaunchParachute,
    ToggleParachuteGlide,
    ToggleScubaDive,
    ToggleEagleEye,
    ToggleHandFlamePtfx,
    MaxAllPlayerStats,
    AdjustWardrobeSlot(u8),
    PlayerEmoteAction(u8),
    RestrainNearestPed,
    ToggleCarryNearestPed,
    SummonPetCompanion,
    ToggleRideNearestPed,
    WarpToNearestTrain,
    ToggleVehNeonChannel(usize),
    ToggleVehExtra(u32),
    AdjustVehGravity,
    AdjustVehMaxSpeed,
    AdjustVehSlamZ,
    ToggleVehSlipstream,
    ToggleVehWheelFirePtfx,
    ToggleVehTowMagnet,
    ToggleVehLockState,
    ToggleVehEnginePower,
    ToggleVehAlarm,
    ToggleVehRadioMute,
    AdjustVehTintParam,
    AdjustVehAlpha,
    VehicleDoorLatch(i32, bool),
    IgniteVehicleEngine,
    CycleExplosionTag,
    ToggleTriggerbot,
    ToggleTranqRounds,
    AdjustWeaponSoot,
    AdjustWeaponDirt,
    AdjustWeaponRust,
    ScanLiveAttachments,
    EquipLiveAttachment(usize),
    RemoveLiveAttachment(usize),
    // Schema v12.0 Live Waypoint Setter/Clearer & Real MetaPed Outfits
    SetWaypointAhead,
    SetWaypointPreset(usize),
    ClearWaypoint,
    ScanLiveOutfits,
    ApplyLiveOutfit(usize),
    CycleLiveOutfit,
    // Schema v13: Skin Changer, Body Fat/Muscle, LOD Scale, Disable NPCs/Traffic
    BecomePlayerSkin(usize),
    RestoreOriginalSkin,
    CycleSkinFilter,
    ClearSkinSearch,
    InspectSkinningRvas,
    InspectSkinningPlan,
    AdjustGpuFat,
    AdjustGpuMuscle,
    ResetGpuSculptor,
    AdjustBodyFat,
    AdjustBodyMuscle,
    AdjustBodyPhysiqueScale,
    ToggleLockPhysique,
    ApplyPhysiqueQuickPreset(u8),
    CycleNativeBodyPreset,
    ApplyNativeBodyPreset,
    ResetBodyPhysique,
    ToggleDisableAllNpcs,
    ToggleDisableAllTraffic,
    AdjustLodScale,
    SetLodScalePreset(u16),
    AdjustWeatherIntensity,
    ToggleNativeNightVision,
    ToggleNativeThermalVision,
    LaunchFireworkShow,
    AdjustCameraFov,
    ResetCameraFov,
    SpoonerCycleAttachBone,
    SpoonerAdjustSelectedAlpha,
    SpoonerAdjustSelectedScale,
    SpoonerToggleSelectedCollision,
    SpoonerDropPortal(u8),
    SpoonerCycleTaskSeq,
    // Settings
    ApplyTheme(usize),
    ApplyCustomTheme(usize),
    AdjustColourR(ColourTarget),
    AdjustColourG(ColourTarget),
    AdjustColourB(ColourTarget),
    AdjustColourA(ColourTarget),
    ApplyPresetColour(ColourTarget, usize),
    ToggleRainbow,
    SetFont(FontTarget, MenuFont),
    AdjustMenuPosX,
    AdjustMenuPosY,
    ResetMenuPos,
    ToggleGradients,
    ToggleTitleboxGlobe,
    ToggleThinLine,
    ToggleCentreTitle,
    ToggleCentreOptions,
    ToggleCentreBreaks,
    ToggleMouseSupport,
    ToggleCategoryBanners,
    ToggleShowPreviews,
    SnapLivePreview,
    ToggleQuickHotkeys,
    CycleOpenKey,
    ToggleSoundEnabled,
    AdjustSoundVolume,
    TestSound(MenuSound),
    ReloadCustomSounds,
    ToggleSyncConfig,
    SaveConfigNow,
    ResetMenuSettings,
}

#[derive(Clone, Debug)]
pub struct MenuItem {
    pub label: String,
    pub is_break: bool,
    pub right: ItemRight,
    pub description: String,
    pub is_live: bool,
    pub preview_colour: Option<Rgba>,
    pub preview_spec: Option<PreviewSpec>,
    pub action: Action,
}

// is_live is an informational rendering flag elsewhere in the menu.
// Only explicitly availability-gated features turn a missing backend into
// a non-actionable tag. Do not globally disable offline/visual options.
fn gate_schema13_item(item: &mut MenuItem, rvas: &trainer::RvaTable) {
    let native_population = hook::is_installed() && crate::native_fitness::population_enabled(rvas);
    let available = match item.action {
        Action::AdjustPedDensity | Action::ToggleDisableAllNpcs | Action::ToggleDecreasePeds =>
            rvas.loaded && (native_population || [
                rvas.ped_density_mult_1, rvas.ped_density_mult_2, rvas.ped_density_mult_3,
                rvas.ped_density_mult_4, rvas.ped_density_mult_5, rvas.ped_density_mult_6,
            ].into_iter().any(|rva| rva != 0)),
        Action::AdjustVehDensity | Action::ToggleDisableAllTraffic | Action::ToggleDecreaseVehs =>
            rvas.loaded && (native_population || rvas.veh_density_mult_1 != 0 || rvas.veh_density_mult_2 != 0),
        Action::LoadSpoonerScene(_) => !hook::scene_load_busy() && hook::is_installed(),
        Action::InspectSkinningPlan => hook::skinning_plan_available(rvas),
        Action::AdjustGpuFat | Action::AdjustGpuMuscle => hook::gpu_sculpt_available(rvas),
        Action::AdjustBodyFat | Action::AdjustBodyMuscle | Action::AdjustBodyPhysiqueScale
        | Action::ToggleLockPhysique | Action::ApplyPhysiqueQuickPreset(_)
        | Action::CycleNativeBodyPreset | Action::ApplyNativeBodyPreset | Action::ResetBodyPhysique
        | Action::AdjustLodScale | Action::SetLodScalePreset(_)
        | Action::BecomePlayerSkin(_) | Action::RestoreOriginalSkin
        | Action::OpenTextPrompt(TextPromptKind::CustomSkinHash) => item.is_live,
        _ => return,
    };
    if !available {
        item.action = Action::None;
        item.right = ItemRight::Tag("Unavailable".into());
        item.is_live = false;
    }
}

#[cfg(test)]
mod schema13_availability_tests {
    use super::*;

    #[test]
    fn unavailable_physique_is_not_actionable() {
        let mut item = MenuItem::slider("Fat", "Not set".into(), Action::AdjustBodyFat, "", false);
        gate_schema13_item(&mut item, &trainer::RvaTable::default());
        assert!(matches!(item.action, Action::None));
        assert!(matches!(item.right, ItemRight::Tag(_)));
    }

    #[test]
    fn mapped_population_keeps_action_without_optional_native() {
        let mut item = MenuItem::slider("Ped Density", "1.00x".into(), Action::AdjustPedDensity, "", true);
        let r = trainer::RvaTable { loaded: true, ped_density_mult_1: 1, ..Default::default() };
        gate_schema13_item(&mut item, &r);
        assert!(matches!(item.action, Action::AdjustPedDensity));
        assert!(matches!(item.right, ItemRight::Slider { adjustable: true, .. }));
    }

    #[test]
    fn missing_population_is_not_actionable() {
        let mut item = MenuItem::option("Traffic", Action::ToggleDisableAllTraffic, "", true);
        gate_schema13_item(&mut item, &trainer::RvaTable::default());
        assert!(matches!(item.action, Action::None));
    }
}

impl MenuItem {
    fn submenu(label: &str, sub: SubmenuId, desc: &str, is_live: bool) -> Self {
        Self {
            label: label.to_owned(),
            is_break: false,
            right: ItemRight::SubmenuArrow,
            description: desc.to_owned(),
            is_live,
            preview_colour: None,
            preview_spec: None,
            action: Action::OpenSub(sub),
        }
    }

    fn option(label: &str, action: Action, desc: &str, is_live: bool) -> Self {
        Self {
            label: label.to_owned(),
            is_break: false,
            right: ItemRight::None,
            description: desc.to_owned(),
            is_live,
            preview_colour: None,
            preview_spec: None,
            action,
        }
    }

    fn toggle(label: &str, on: bool, action: Action, desc: &str, is_live: bool) -> Self {
        Self {
            label: label.to_owned(),
            is_break: false,
            right: ItemRight::ToggleGlobe(on),
            description: desc.to_owned(),
            is_live,
            preview_colour: None,
            preview_spec: None,
            action,
        }
    }

    fn tick(label: &str, active: bool, action: Action, desc: &str, is_live: bool) -> Self {
        Self {
            label: label.to_owned(),
            is_break: false,
            right: ItemRight::Tick(active),
            description: desc.to_owned(),
            is_live,
            preview_colour: None,
            preview_spec: None,
            action,
        }
    }

    fn slider(label: &str, value: String, action: Action, desc: &str, is_live: bool) -> Self {
        Self {
            label: label.to_owned(),
            is_break: false,
            right: ItemRight::Slider {
                text: value,
                adjustable: true,
            },
            description: desc.to_owned(),
            is_live,
            preview_colour: None,
            preview_spec: None,
            action,
        }
    }

    fn tag(label: &str, tag: String, desc: &str, is_live: bool) -> Self {
        Self {
            label: label.to_owned(),
            is_break: false,
            right: ItemRight::Tag(tag),
            description: desc.to_owned(),
            is_live,
            preview_colour: None,
            preview_spec: None,
            action: Action::None,
        }
    }

    fn sep(label: &str) -> Self {
        Self {
            label: label.to_owned(),
            is_break: true,
            right: ItemRight::None,
            description: String::new(),
            is_live: false,
            preview_colour: None,
            preview_spec: None,
            action: Action::None,
        }
    }

    fn with_preview(mut self, c: Rgba) -> Self {
        self.preview_colour = Some(c);
        self
    }

    fn with_preview_spec(mut self, spec: PreviewSpec) -> Self {
        self.preview_spec = Some(spec);
        self
    }
}

/// Bottom-left Sandbox feed notification toast (`Game::Print::PrintBottomLeft`).
#[derive(Clone, Debug)]
pub struct FeedToast {
    pub sender: String,
    pub subtitle: String,
    pub body: String,
    pub created_at: Instant,
    pub duration: Duration,
}

impl FeedToast {
    pub fn alpha(&self, now: Instant) -> f32 {
        let elapsed = now.saturating_duration_since(self.created_at).as_secs_f32();
        let total = self.duration.as_secs_f32();
        if elapsed >= total {
            return 0.0;
        }
        let fade_in = (0.85 + elapsed / 0.08).min(1.0);
        let fade_out = ((total - elapsed) / 0.45).min(1.0);
        fade_in.min(fade_out).clamp(0.0, 1.0)
    }
}

/// Curated live ambient GI / weather mood presets wired directly into `ambient.rs`!
pub struct LightingPreset {
    pub name: &'static str,
    pub level: f32,
    pub tint: [f32; 3],
    pub ssao_strength: f32,
    pub ssao_radius: f32,
    pub hemi: bool,
    pub desc: &'static str,
}

pub const LIGHTING_PRESETS: &[LightingPreset] = &[
    LightingPreset {
        name: "Cool Cinematic (Run12 Default)",
        level: 0.22,
        tint: [0.84, 0.90, 1.00],
        ssao_strength: 1.10,
        ssao_radius: 0.70,
        hemi: true,
        desc: "Balanced cool sky bounce + depth SSAO",
    },
    LightingPreset {
        name: "Metro City Golden Sunset",
        level: 0.30,
        tint: [1.00, 0.74, 0.56],
        ssao_strength: 1.15,
        ssao_radius: 0.80,
        hemi: true,
        desc: "Warm amber-rose Oceanfront Beach sunset bounce",
    },
    LightingPreset {
        name: "Metro Neon Night",
        level: 0.14,
        tint: [0.64, 0.82, 1.00],
        ssao_strength: 1.35,
        ssao_radius: 0.85,
        hemi: true,
        desc: "Deep electric midnight ambience with crisp shadows",
    },
    LightingPreset {
        name: "Extra Sunny Tropical Noon",
        level: 0.42,
        tint: [1.00, 0.97, 0.90],
        ssao_strength: 0.95,
        ssao_radius: 0.65,
        hemi: true,
        desc: "Bright Metro sun fill with gentle occlusion",
    },
    LightingPreset {
        name: "Hurricane Overcast",
        level: 0.18,
        tint: [0.72, 0.80, 0.88],
        ssao_strength: 1.40,
        ssao_radius: 0.95,
        hemi: true,
        desc: "Moody slate storm diffuse fill",
    },
    LightingPreset {
        name: "Coastal Morning Fog",
        level: 0.36,
        tint: [0.84, 0.94, 0.98],
        ssao_strength: 0.75,
        ssao_radius: 0.60,
        hemi: true,
        desc: "Soft misty cyan-white coastal fill",
    },
    LightingPreset {
        name: "Vice Synthwave Magenta",
        level: 0.24,
        tint: [1.00, 0.54, 0.88],
        ssao_strength: 1.20,
        ssao_radius: 0.75,
        hemi: true,
        desc: "Stylized 80s Vice neon pink-violet ambient bounce",
    },
    LightingPreset {
        name: "Studio Bright (Inspect)",
        level: 0.65,
        tint: [1.00, 1.00, 1.00],
        ssao_strength: 0.45,
        ssao_radius: 0.50,
        hemi: false,
        desc: "High-visibility flat ambient fill for model inspection",
    },
];

pub const VISION_PRESETS: &[(&str, &str)] = &[
    ("None (Stock)", "No GPU Post-FX filter (0.00 ms bypass)"),
    ("Night Vision (NVG)", "LIVE HLSL green phosphor gain + grain + scanlines + binocular vignette"),
    ("FLIR Thermal Vision", "LIVE HLSL Ironbow luminance-to-heat palette + thermal grid"),
    ("Vice 80s Neon", "LIVE HLSL electric cyan shadows & hot Vice pink highlights"),
    ("Metro Golden Hour", "LIVE HLSL warm coastal sunset amber highlights & teal shadows"),
    ("Miami Noir (B&W)", "LIVE HLSL crisp silver-halide high-contrast monochrome + vignette"),
    ("Cyberpunk Magenta", "LIVE HLSL electric violet-magenta mids & cyan speculars"),
    ("EMP Darken", "LIVE HLSL nocturnal blackout atmospheric grade"),
    ("Drunk Warp", "LIVE HLSL sinusoidal wave distortion + RGB chromatic aberration"),
];

pub const CROSSHAIR_STYLES: &[&str] = &["Off", "Classic Dot", "Tactical Cross", "Vice Neon Ring"];
pub const FPS_CAPS: &[(u32, &str)] = &[
    (0, "Uncapped"),
    (30, "30 FPS (Console)"),
    (45, "45 FPS"),
    (60, "60 FPS"),
    (90, "90 FPS"),
    (120, "120 FPS"),
];

pub const FUN_GUN_MODES: &[&str] = &[
    "Off",
    "Teleport Gun (Approximate Aim)",
    "Explosive Impact Gun",
    "Delete Gun (Aim Ray)",
    "Vehicle Launcher Gun",
    "Gravity / Magnet Gun",
    "Airstrike Barrage Gun",
    "Slingshot / Launch Gun",
    "Bodyguard Spawner Gun",
    "Attacker Spawner Gun",
    "Flame Stream Gun",
    "Grapple Hook Gun",
    "Freeze Entity Gun",
    "Vehicle Hijack Gun",
    "Soul-Switch Gun",
    "Revive / Heal Gun",
    "Rope / Tow Tether Gun",
    "Paintball Recolor Gun",
];

pub const EXPLOSION_TAGS: &[(i32, &str)] = &[
    (4, "Hi-Octane (4)"),
    (0, "Grenade (0)"),
    (1, "Sticky Bomb (1)"),
    (2, "Molotov (2)"),
    (9, "Dir Flame (9)"),
    (10, "Water Hydrant (10)"),
    (13, "Smoke Grenade (13)"),
    (14, "BZ Gas (14)"),
    (16, "Extinguisher (16)"),
    (20, "Bird Crap (20)"),
    (21, "Firework (21)"),
    (22, "Torpedo (22)"),
    (25, "Dynamite (25)"),
    (32, "Phosphorous (32)"),
    (33, "Lightning Strike (33)"),
    (39, "Tanker Blast (39)"),
];

pub const SPOONER_ATTACH_BONES: &[&str] = &[
    "Root (Center)",
    "Ped Head",
    "Ped Right Hand",
    "Ped Left Hand",
    "Ped Spine / Back",
    "Vehicle Roof",
    "Vehicle Hood",
    "Vehicle Front Bumper",
    "Vehicle Trunk",
];

pub const SPOONER_TASK_SEQS: &[&str] = &[
    "Off",
    "Patrol & Scenario Loop",
    "Guard & Defend Loop",
    "Drive & Cruise Loop",
    "Scenario & HandsUp Loop",
];

pub const VEH_GRAVITY_PRESETS: &[(f32, &str)] = &[
    (0.0, "Zero-G (0.0)"),
    (2.45, "Moon (2.45)"),
    (5.0, "Low (5.0)"),
    (9.8, "Earth (9.8)"),
    (18.0, "Heavy (18.0)"),
    (29.4, "Super-Glue (29.4)"),
];

pub const WARDROBE_SLOT_NAMES: &[&str] = &[
    "Head / Hair Slot",
    "Torso / Jacket Slot",
    "Legs / Pants Slot",
    "Shoes / Footwear Slot",
    "Hat / Mask / Acc Slot",
    "Beard / Grooming Slot",
];

pub const AUTOPILOT_STYLES: &[&str] = &[
    "Normal Cruise",
    "Careful Obey",
    "Rush / Avoid",
    "Ignore Lights",
];

pub const SPOONER_ATTACH_TARGETS: &[&str] = &[
    "Detached (Free)",
    "Player Ped",
    "Current Vehicle",
    "Prev Spooner Ent",
];

pub const PED_SPAWN_ROLES: &[&str] = &[
    "Neutral NPC",
    "Armed Defender",
    "Armed Attacker",
];

pub const METRO_LOCATIONS: &[(&str, [f32; 3])] = &[
    ("Coastal Harbor Pier", [-2432.8, -5869.0, 4.6]),
    ("Oceanfront Boardwalk", [1420.0, -1840.0, 12.0]),
    ("Downtown Financial Plaza", [620.0, -1120.0, 28.0]),
    ("South Bay Marina", [1640.0, -2450.0, 8.0]),
    ("Metro International Runway", [-480.0, -2950.0, 14.0]),
    ("East Coast Causeway", [1150.0, -680.0, 16.0]),
    ("Northern Bay Overpass", [210.0, 1240.0, 32.0]),
    ("Palm Strip Boulevard", [1520.0, -1420.0, 10.0]),
    ("Harbor Container Terminal", [-920.0, -2640.0, 11.0]),
    ("Westside Industrial Yard", [-1680.0, -1140.0, 18.0]),
    ("Wetlands Airboat Dock", [-2150.0, 420.0, 5.5]),
    ("Cypress Marsh Overlook", [-2840.0, 1180.0, 7.0]),
    ("Central Agricultural Basin", [-850.0, 2450.0, 22.0]),
    ("North Ridge National Park", [420.0, 4120.0, 145.0]),
    ("Alpine Summit Lookout", [780.0, 4680.0, 290.0]),
    ("Pine Valley Airstrip", [-340.0, 3220.0, 48.0]),
    ("Coral Archipelago Bridge", [-1890.0, -4920.0, 14.0]),
    ("Southern Lighthouse Point", [-3120.0, -6410.0, 12.0]),
    ("Lagoon Boat Launch", [-1420.0, -4180.0, 5.0]),
    ("Metro Racing Speedway", [940.0, 1820.0, 26.0]),
    ("Sunset Beach Promenade", [1710.0, -1980.0, 8.5]),
    ("Midtown Neon District", [880.0, -1350.0, 19.0]),
    ("Riverfront Amphitheater", [310.0, -780.0, 15.0]),
    ("Eastside Cargo Docks", [1280.0, -2810.0, 9.0]),
    ("Regional Correctional Facility", [-1480.0, 1960.0, 24.0]),
    ("Coastal Golf and Country Club", [1190.0, -150.0, 18.0]),
    ("High-Altitude Launch (500m)", [1420.0, -1840.0, 500.0]),
    ("Stratosphere Skydive (1200m)", [620.0, -1120.0, 1200.0]),
    ("Island Chain Skydive (800m)", [-2432.8, -5869.0, 800.0]),
    ("Mountain Peak Jump (900m)", [780.0, 4680.0, 900.0]),
    ("Open Ocean Offshore", [2650.0, -2200.0, 15.0]),
];

pub const VEHICLE_CATEGORIES: &[&str] = &[
    "All Vehicles",
    "Built-In Cheats",
    "Cars",
    "Bikes & Cycles",
    "Boats & Watercraft",
    "Helicopters & Blimps",
    "Planes",
    "Trains",
    "Special Vehicles",
];

pub const VEHICLE_CATALOG: &[(&str, &str)] = &[
    ("Cheetah Classic (Vice)", "Sports Classics"),
    ("Infernus Classic", "Sports Classics"),
    ("Banshee GTS", "Super"),
    ("Coquette D10", "Sports"),
    ("Comet Retro Custom", "Sports"),
    ("Buffalo STX", "Muscle"),
    ("Dominator GT", "Muscle"),
    ("Vice Police Interceptor", "Emergency"),
    ("Buzzard Attack Chopper", "Helicopters"),
    ("Seashark Jet Ski", "Boats"),
];

pub const SPOONER_PROPS: &[&str] = &[
    "Stunt Ramp (Large)",
    "Vice Neon Palm Tree",
    "Beach Parasol & Chair",
    "Concrete Road Barrier",
    "Floodlight Rig",
    "Shipping Container (Blue)",
];

#[derive(Clone, Debug)]
pub struct SavedCoord {
    pub name: String,
    pub coords: [f32; 3],
}

/// Complete Menyoo menu runtime state.
pub struct MenyooState {
    pub stuff_dir: PathBuf,
    pub cfg: MenyooConfig,
    pub is_open: bool,
    pub first_open_done: bool,
    pub current_sub: SubmenuId,
    /// Last open submenu (`Menu::LOOCsub` in MenyooSP!).
    pub looc_sub: SubmenuId,
    pub current_op: usize,
    pub stack: Vec<(SubmenuId, usize)>,
    pub using_controller: bool,

    /// Rainbow fader phase (0..360 deg).
    pub rainbow_hue: f32,
    pub last_rainbow_tick: Instant,
    /// Animated header glare sweep phase (seconds).
    pub start_time: Instant,
    /// Bottom-left Sandbox feed notifications (up to 3 stacked).
    pub toasts: Vec<FeedToast>,
    /// Dirty flag for zero-waste GPU texture uploads.
    pub dirty: bool,
    pub last_auto_save: Instant,

    // Live lighting state (synced to `BRIDGE` -> `ambient.rs`)
    pub ambient_level: f32,
    pub ambient_tint: [u8; 3],
    pub ssao_strength: f32,
    pub ssao_radius: f32,
    pub ambient_hemi: bool,
    pub emp_blackout: bool,
    pub active_lighting_preset: Option<usize>,

    // Live PC KB+M & Input state
    pub mouse_sens: f32,
    pub mouse_deadzone: f32,
    pub mouse_invert_y: bool,
    pub auto_sprint: bool,
    pub auto_drive: bool,
    pub disable_rumble: bool,
    pub rapid_fire: bool,
    pub rapid_fire_hz: u32,

    // Classic Menyoo trainer toggles (persisted & bridge-ready for Engine scrNative)
    pub player_invincible: bool,
    pub player_invisible: bool,
    pub player_no_ragdoll: bool,
    pub player_seatbelt: bool,
    pub player_super_run: bool,
    pub player_super_jump: bool,
    pub player_never_wanted: bool,
    pub player_wanted_level: i32,
    pub player_auto_clean: bool,
    pub player_ignored: bool,
    pub player_inf_stamina: bool,
    pub player_inf_armor: bool,
    pub player_inf_cores_special: bool,
    pub player_no_witnesses: bool,
    pub player_one_shot_npcs: bool,
    pub player_never_drown: bool,
    pub player_bulletproof_in_veh: bool,
    pub player_no_melee_ko: bool,
    pub player_keep_props: bool,
    pub player_leave_engine_on: bool,
    pub player_no_auto_holster: bool,
    pub player_stealth_stance: bool,
    pub player_zero_g_ragdoll: bool,
    /// Bitmask of individually toggled `eDamageProofFlags` (0=Bullet, 1=Fire, 2=Collision, 3=Melee, 6=Explosion, 11=Projectile).
    pub player_proofs_mask: u32,
    pub wardrobe_seed: u32,
    pub bodyguard_follow: bool,
    pub ped_spawn_role: u8,
    pub ped_spawn_invincible: bool,
    pub ped_weapon_idx: usize,
    pub ped_riot_mode: bool,
    pub player_drunk_mode: bool,
    pub player_super_swim: bool,
    pub freecam_enabled: bool,
    pub noclip_speed: f32,

    pub veh_invincible: bool,
    pub veh_invisible: bool,
    pub veh_frozen: bool,
    pub veh_auto_repair: bool,
    pub veh_rainbow: bool,
    pub veh_rainbow_neon: bool,
    pub veh_auto_flip: bool,
    pub veh_bulletproof_tires: bool,
    pub veh_drift_mode: bool,
    pub veh_grip_mult: f32,
    pub veh_drive_on_water: bool,
    pub water_plane_z: f32,
    pub veh_super_downforce: bool,
    pub veh_ramp_plow: bool,
    pub autopilot_speed: f32,
    pub autopilot_style: u32,
    pub veh_gloss: f32,
    pub veh_livery: u8,
    pub veh_fuel_rate: f32,
    pub veh_horn_boost: bool,
    pub veh_fly: bool,
    pub veh_weapons: bool,
    pub veh_power_mult: f32,
    pub veh_inf_fuel: bool,
    pub veh_headlights: bool,
    pub veh_high_beams: bool,
    pub veh_aux_lights: bool,
    pub veh_siren: bool,
    pub veh_light_mult: f32,
    pub veh_light_mode: u32,
    pub veh_mod_bits_mask: u64,
    pub veh_smoke_rgb: [u8; 3],
    pub veh_car_jump: bool,
    pub veh_super_brake: bool,
    pub veh_sticky_tires: bool,
    pub veh_custom_rgb: [u8; 3],
    pub veh_sec_rgb: [u8; 3],
    pub veh_neon_enabled: bool,
    pub veh_neon_rgb: [u8; 3],
    pub veh_dirt_level: f32,
    pub veh_mod_kit: u32,
    pub veh_category_idx: usize,
    pub live_vehicles: Vec<CheatVehicleEntry>,
    pub live_vehicles_scanned: bool,
    pub live_vehicles_named: bool,
    pub live_props: Vec<PropCatalogEntry>,
    pub live_props_scanned: bool,
    pub live_peds: Vec<PedCatalogEntry>,
    pub live_peds_scanned: bool,
    pub live_weapons: Vec<WeaponCatalogEntry>,
    pub live_weapons_scanned: bool,
    pub live_weapons_named: bool,
    pub live_weathers: Vec<WeatherCatalogEntry>,
    pub live_weathers_scanned: bool,

    pub wep_category_idx: usize,
    pub fun_gun_mode: usize,
    pub wep_inf_ammo: bool,
    pub wep_no_reload: bool,
    pub wep_explosive: bool,
    pub wep_fire: bool,
    pub wep_explosive_melee: bool,
    pub wep_one_hit: bool,
    pub wep_damage_mult: f32,
    pub wep_no_degradation: bool,
    pub wep_fast_reload: bool,
    pub wep_aimbot: bool,
    pub wep_flashlight: bool,

    pub world_gravity: f32,
    pub moon_gravity: bool,

    pub time_hour: i32,
    pub time_minute: i32,
    pub time_paused: bool,
    pub time_sync_system: bool,
    pub clock_speed_idx: usize,
    pub last_clock_sync: Instant,

    pub custom_coords: [f32; 3],
    pub favourite_coords: Vec<SavedCoord>,

    pub spooner_mode: bool,
    pub spooner_dynamic: bool,
    pub spooner_invincible: bool,
    pub spooner_box: bool,

    pub decrease_peds: bool,
    pub decrease_vehs: bool,
    pub ped_density: f32,
    pub veh_density: f32,
    pub jump_around: bool,
    pub meteor_shower: bool,
    pub black_hole_mode: bool,
    pub anti_grav_traffic: bool,
    pub rainbow_traffic: bool,

    pub perfmon_mode: u32,

    // Live QPC Game Speed & Bullet Time
    pub timescale: f32,
    pub bullet_time_on_aim: bool,
    pub bullet_time_scale: f32,

    // Cleanroom hot-reloadable RVA table, live world telemetry & memory scanner
    pub rvas: RvaTable,
    pub world: WorldTelemetry,
    pub prev_world_xyz: Option<([f32; 3], Instant)>,
    pub scanner: MemScanner,
    pub engine_weather_id: i32,
    pub engine_weather_locked: bool,
    pub last_world_poll: Instant,
    last_fitness_poll: Instant,
    cash_amount_index: usize,
    stamina_multiplier_steps: [u8; 2],

    // Search, custom themes, saved vehicles/scenes & in-menu keyboard text prompt
    pub vehicle_search: String,
    pub weapon_search: String,
    pub prop_search: String,
    pub ped_search: String,
    pub custom_themes: Vec<String>,
    pub saved_vehicles: Vec<String>,
    pub spooner_scenes: Vec<String>,
    pub saved_outfits: Vec<String>,
    pub text_prompt: Option<TextPrompt>,

    // Funny DirectX 12 / Metro Quirks state
    pub geofence_alert_mode: bool,
    pub metro_headline_idx: usize,

    // Schema v11.0 Complete Master Edition state
    pub player_cctv_shield: bool,
    pub player_no_open_carry_panic: bool,
    pub player_breathe_fire: bool,
    pub player_ghost_rider: bool,
    pub player_forcefield: bool,
    pub player_scale: f32,
    pub player_alpha: u8,
    pub player_parachute_glide: bool,
    pub player_scuba_dive: bool,
    pub player_eagle_eye: bool,
    pub player_hand_flame_ptfx: bool,
    pub wardrobe_slots: [u32; 6],
    pub veh_neon_channels: [bool; 4],
    pub veh_extras_mask: u32,
    pub veh_gravity_idx: usize,
    pub veh_max_speed: f32,
    pub veh_slam_z: f32,
    pub veh_slipstream: bool,
    pub veh_wheel_fire_ptfx: bool,
    pub veh_locked: bool,
    pub veh_engine_on: bool,
    pub veh_alarm_on: bool,
    pub veh_radio_muted: bool,
    pub veh_tint_param: f32,
    pub veh_alpha: u8,
    pub veh_plate_text: String,
    pub explosion_tag_idx: usize,
    pub wep_triggerbot: bool,
    pub wep_tranq_rounds: bool,
    pub wep_soot: f32,
    pub wep_dirt: f32,
    pub wep_rust: f32,
    pub live_attachments: Vec<WeaponAttachmentEntry>,
    pub live_attachments_scanned: bool,
    pub last_equipped_att_hash: u32,
    pub live_outfits: Vec<OutfitCatalogEntry>,
    pub live_outfits_scanned: bool,
    pub active_outfit_idx: usize,
    pub weather_intensity: f32,
    pub native_nightvision: bool,
    pub native_thermalvision: bool,
    pub cam_fov_deg: f32,
    pub spooner_sel_alpha: u8,
    pub spooner_sel_scale: f32,
    pub spooner_sel_collision: bool,
    pub spooner_task_seq_idx: usize,
    /// When `Some(slot)` (`0..=7`), the input thread captures the next pressed key to rebind FreeCam!
    pub pending_rebind: Option<u8>,
    pub first_person_mode: bool,
    pub fp_eye_z: f32,
    pub fp_fwd_off: f32,
    pub fp_fov_deg: f32,
    pub fp_hide_ped: bool,
    pub fp_veh_mode: u32,
    pub detached_cam_mode: bool,
    pub mayhem_traffic: bool,
    pub hulk_slam_loop: bool,
    pub grapple_pull_mode: bool,
    pub freeze_world_photo: bool,
    // Schema v13 community features: Skin Changer, Body Fat/Muscle, LOD Scale, Disable NPCs/Traffic
    pub disable_all_npcs: bool,
    pub disable_all_traffic: bool,
    pub lod_scale: f32,
    pub body_preset_idx: usize,
    pub skin_filter_idx: usize,
    pub skin_search: String,
    pub active_skin_label: String,
    pub seen_skin_swap_seq: u64,
}

impl MenyooState {
    pub fn new() -> Self {
        let stuff_dir = resolve_stuff_dir();
        let cfg = MenyooConfig::load(&stuff_dir);
        let rvas = RvaTable::load(&stuff_dir);
        let favourite_coords = trainer::load_favourites(&stuff_dir);
        let custom_themes = trainer::list_custom_themes(&stuff_dir);
        let saved_vehicles = trainer::list_saved_vehicles(&stuff_dir);
        let spooner_scenes = trainer::list_spooner_scenes(&stuff_dir);
        let saved_outfits = trainer::list_saved_outfits(&stuff_dir);
        sound::set_enabled(cfg.sound_enabled);
        sound::set_volume(cfg.sound_volume);
        sound::load_custom_bank(&stuff_dir.join("Sounds"));

        // Seed lighting sliders from launch env vars so Menyoo starts matching Run12!
        let ambient_level = std::env::var("MENYOO_DX12_AMBIENT")
            .ok()
            .and_then(|v| v.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite() && *v >= 0.0)
            .unwrap_or(0.22);
        let ambient_tint = parse_env_tint().unwrap_or([214, 230, 255]);
        let (ssao_strength, ssao_radius) = parse_env_shade().unwrap_or((1.10, 0.70));
        let ambient_hemi =
            std::env::var_os("MENYOO_DX12_AMBIENT_HEMI").is_none_or(|v| v != "0");

        let mouse_sens = std::env::var("MENYOO_DX12_MOUSE_SENS")
            .ok()
            .and_then(|v| v.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(1.0);
        let mouse_deadzone = std::env::var("MENYOO_DX12_MOUSE_DEADZONE")
            .ok()
            .and_then(|v| v.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite())
            .unwrap_or(0.22)
            .clamp(0.0, 0.5);
        let mouse_invert_y =
            std::env::var_os("MENYOO_DX12_MOUSE_INVERT_Y").is_some_and(|v| v == "1");

        let mut state = Self {
            stuff_dir,
            cfg,
            is_open: false,
            first_open_done: false,
            current_sub: SubmenuId::MainMenu,
            looc_sub: SubmenuId::MainMenu,
            current_op: 0,
            stack: Vec::new(),
            using_controller: false,
            rainbow_hue: 180.0,
            last_rainbow_tick: Instant::now(),
            start_time: Instant::now(),
            toasts: Vec::new(),
            dirty: true,
            last_auto_save: Instant::now(),
            ambient_level,
            ambient_tint,
            ssao_strength,
            ssao_radius,
            ambient_hemi,
            emp_blackout: false,
            active_lighting_preset: Some(0),
            mouse_sens,
            mouse_deadzone,
            mouse_invert_y,
            auto_sprint: false,
            auto_drive: false,
            disable_rumble: false,
            rapid_fire: false,
            rapid_fire_hz: 12,
            player_invincible: false,
            player_invisible: false,
            player_no_ragdoll: false,
            player_seatbelt: false,
            player_super_run: false,
            player_super_jump: false,
            player_never_wanted: false,
            player_wanted_level: 0,
            player_auto_clean: false,
            player_ignored: false,
            player_inf_stamina: false,
            player_inf_armor: false,
            player_inf_cores_special: false,
            player_no_witnesses: false,
            player_one_shot_npcs: false,
            player_never_drown: false,
            player_bulletproof_in_veh: false,
            player_no_melee_ko: false,
            player_keep_props: false,
            player_leave_engine_on: false,
            player_no_auto_holster: false,
            player_stealth_stance: false,
            player_zero_g_ragdoll: false,
            player_proofs_mask: 0,
            wardrobe_seed: 0,
            bodyguard_follow: true,
            ped_spawn_role: 1,
            ped_spawn_invincible: true,
            ped_weapon_idx: 0,
            ped_riot_mode: false,
            player_drunk_mode: false,
            player_super_swim: false,
            freecam_enabled: false,
            noclip_speed: 1.0,
            veh_invincible: false,
            veh_invisible: false,
            veh_frozen: false,
            veh_auto_repair: false,
            veh_rainbow: false,
            veh_rainbow_neon: false,
            veh_auto_flip: false,
            veh_bulletproof_tires: false,
            veh_drift_mode: false,
            veh_grip_mult: 1.0,
            veh_drive_on_water: false,
            water_plane_z: 0.45,
            veh_super_downforce: false,
            veh_ramp_plow: false,
            autopilot_speed: 28.0,
            autopilot_style: 0,
            veh_gloss: 0.5,
            veh_livery: 0,
            veh_fuel_rate: 1.0,
            veh_horn_boost: false,
            veh_fly: false,
            veh_weapons: false,
            veh_power_mult: 1.0,
            veh_inf_fuel: false,
            veh_headlights: false,
            veh_high_beams: false,
            veh_aux_lights: false,
            veh_siren: false,
            veh_light_mult: 1.0,
            veh_light_mode: 0,
            veh_mod_bits_mask: 0,
            veh_smoke_rgb: [0, 255, 220],
            veh_car_jump: false,
            veh_super_brake: false,
            veh_sticky_tires: false,
            veh_custom_rgb: [0, 210, 255],
            veh_sec_rgb: [255, 68, 168],
            veh_neon_enabled: false,
            veh_neon_rgb: [0, 255, 220],
            veh_dirt_level: 0.0,
            veh_mod_kit: 0,
            veh_category_idx: 0,
            live_vehicles: Vec::new(),
            live_vehicles_scanned: false,
            live_vehicles_named: false,
            live_props: Vec::new(),
            live_props_scanned: false,
            live_peds: Vec::new(),
            live_peds_scanned: false,
            live_weapons: Vec::new(),
            live_weapons_scanned: false,
            live_weapons_named: false,
            live_weathers: Vec::new(),
            live_weathers_scanned: false,
            wep_category_idx: 0,
            fun_gun_mode: 0,
            wep_inf_ammo: false,
            wep_no_reload: false,
            wep_explosive: false,
            wep_fire: false,
            wep_explosive_melee: false,
            wep_one_hit: false,
            wep_damage_mult: 1.0,
            wep_no_degradation: false,
            wep_fast_reload: false,
            wep_aimbot: false,
            wep_flashlight: false,
            world_gravity: 1.0,
            moon_gravity: false,
            time_hour: 16,
            time_minute: 20,
            time_paused: false,
            time_sync_system: false,
            clock_speed_idx: 0,
            last_clock_sync: Instant::now() - Duration::from_secs(10),
            custom_coords: [-2353.66, -5527.43, 6.40],
            favourite_coords,
            spooner_mode: false,
            spooner_dynamic: true,
            spooner_invincible: true,
            spooner_box: true,
            decrease_peds: false,
            decrease_vehs: false,
            ped_density: 1.0,
            veh_density: 1.0,
            jump_around: false,
            meteor_shower: false,
            black_hole_mode: false,
            anti_grav_traffic: false,
            rainbow_traffic: false,
            perfmon_mode: 0,
            timescale: 1.0,
            bullet_time_on_aim: false,
            bullet_time_scale: 0.35,
            rvas,
            world: WorldTelemetry::default(),
            prev_world_xyz: None,
            scanner: MemScanner::default(),
            engine_weather_id: 0,
            engine_weather_locked: false,
            last_world_poll: Instant::now() - Duration::from_secs(1),
            last_fitness_poll: Instant::now() - Duration::from_secs(2),
            cash_amount_index: 0,
            stamina_multiplier_steps: [4, 4],
            vehicle_search: String::new(),
            weapon_search: String::new(),
            prop_search: String::new(),
            ped_search: String::new(),
            custom_themes,
            saved_vehicles,
            spooner_scenes,
            saved_outfits,
            text_prompt: None,
            geofence_alert_mode: false,
            metro_headline_idx: 0,
            player_cctv_shield: false,
            player_no_open_carry_panic: false,
            player_breathe_fire: false,
            player_ghost_rider: false,
            player_forcefield: false,
            player_scale: 1.0,
            player_alpha: 255,
            player_parachute_glide: false,
            player_scuba_dive: false,
            player_eagle_eye: false,
            player_hand_flame_ptfx: false,
            wardrobe_slots: [0; 6],
            veh_neon_channels: [false; 4],
            veh_extras_mask: 0,
            veh_gravity_idx: 3, // Earth 9.8
            veh_max_speed: 90.0,
            veh_slam_z: 0.0,
            veh_slipstream: false,
            veh_wheel_fire_ptfx: false,
            veh_locked: false,
            veh_engine_on: true,
            veh_alarm_on: true,
            veh_radio_muted: false,
            veh_tint_param: 0.0,
            veh_alpha: 255,
            veh_plate_text: "MENYOO".into(),
            explosion_tag_idx: 0,
            wep_triggerbot: false,
            wep_tranq_rounds: false,
            wep_soot: 0.0,
            wep_dirt: 0.0,
            wep_rust: 0.0,
            live_attachments: Vec::new(),
            live_attachments_scanned: false,
            last_equipped_att_hash: 0,
            live_outfits: Vec::new(),
            live_outfits_scanned: false,
            active_outfit_idx: 0,
            weather_intensity: 0.5,
            native_nightvision: false,
            native_thermalvision: false,
            cam_fov_deg: 0.0,
            spooner_sel_alpha: 255,
            spooner_sel_scale: 1.0,
            spooner_sel_collision: true,
            spooner_task_seq_idx: 0,
            pending_rebind: None,
            first_person_mode: false,
            fp_eye_z: 0.66,
            fp_fwd_off: 0.14,
            fp_fov_deg: 82.0,
            fp_hide_ped: true,
            fp_veh_mode: 0,
            detached_cam_mode: false,
            mayhem_traffic: false,
            hulk_slam_loop: false,
            grapple_pull_mode: false,
            freeze_world_photo: false,
            disable_all_npcs: false,
            disable_all_traffic: false,
            lod_scale: 1.0,
            body_preset_idx: 0,
            skin_filter_idx: 0,
            skin_search: String::new(),
            active_skin_label: "Original Story Character".into(),
            seen_skin_swap_seq: 0,
        };
        state.sync_bridge();
        // Authentic Routine.cpp:94 compact Sandbox bottom-left load ticker (with a Sandbox Engine wink!)
        let key = state.cfg.open_key_short().to_owned();
        state.push_toast(
            "",
            "",
            &format!("Menyoo PC (Metro) loaded. Press {key} or RB + Left. (Still not F8!)"),
            Duration::from_secs(7),
            false,
        );
        state
    }

    pub fn sync_bridge(&self) {
        BRIDGE.menu_open.store(self.is_open, Ordering::Release);
        BRIDGE
            .open_vk
            .store(u32::from(self.cfg.open_key_vk), Ordering::Relaxed);
        BRIDGE.fc_fwd_vk.store(u32::from(self.cfg.freecam_fwd_vk), Ordering::Relaxed);
        BRIDGE.fc_back_vk.store(u32::from(self.cfg.freecam_back_vk), Ordering::Relaxed);
        BRIDGE.fc_left_vk.store(u32::from(self.cfg.freecam_left_vk), Ordering::Relaxed);
        BRIDGE.fc_right_vk.store(u32::from(self.cfg.freecam_right_vk), Ordering::Relaxed);
        BRIDGE.fc_up_vk.store(u32::from(self.cfg.freecam_up_vk), Ordering::Relaxed);
        BRIDGE.fc_down_vk.store(u32::from(self.cfg.freecam_down_vk), Ordering::Relaxed);
        BRIDGE.fc_turbo_vk.store(u32::from(self.cfg.freecam_turbo_vk), Ordering::Relaxed);
        BRIDGE.fc_toggle_vk.store(u32::from(self.cfg.freecam_toggle_vk), Ordering::Relaxed);
        BRIDGE.awaiting_rebind.store(self.pending_rebind.is_some(), Ordering::Relaxed);
        BRIDGE
            .ambient_level_bits
            .store(self.ambient_level.to_bits(), Ordering::Relaxed);
        BRIDGE.ambient_r_bits.store(
            (f32::from(self.ambient_tint[0]) / 255.0).to_bits(),
            Ordering::Relaxed,
        );
        BRIDGE.ambient_g_bits.store(
            (f32::from(self.ambient_tint[1]) / 255.0).to_bits(),
            Ordering::Relaxed,
        );
        BRIDGE.ambient_b_bits.store(
            (f32::from(self.ambient_tint[2]) / 255.0).to_bits(),
            Ordering::Relaxed,
        );
        BRIDGE
            .ssao_strength_bits
            .store(self.ssao_strength.to_bits(), Ordering::Relaxed);
        BRIDGE
            .ssao_radius_bits
            .store(self.ssao_radius.to_bits(), Ordering::Relaxed);
        BRIDGE
            .ambient_hemi
            .store(self.ambient_hemi, Ordering::Relaxed);
        BRIDGE
            .emp_blackout
            .store(self.emp_blackout, Ordering::Relaxed);

        BRIDGE
            .mouse_sens_bits
            .store(self.mouse_sens.to_bits(), Ordering::Relaxed);
        BRIDGE
            .mouse_deadzone_bits
            .store(self.mouse_deadzone.to_bits(), Ordering::Relaxed);
        BRIDGE
            .mouse_invert_y
            .store(self.mouse_invert_y, Ordering::Relaxed);
        BRIDGE
            .disable_rumble
            .store(self.disable_rumble, Ordering::Relaxed);
        BRIDGE
            .auto_sprint
            .store(self.auto_sprint, Ordering::Relaxed);
        BRIDGE
            .auto_drive
            .store(self.auto_drive, Ordering::Relaxed);
        BRIDGE
            .rapid_fire
            .store(self.rapid_fire, Ordering::Relaxed);
        BRIDGE
            .rapid_fire_hz
            .store(self.rapid_fire_hz, Ordering::Relaxed);

        BRIDGE
            .perfmon_mode
            .store(self.perfmon_mode, Ordering::Relaxed);
        let cap = FPS_CAPS
            .get(self.cfg.fps_cap_idx)
            .map_or(0, |&(fps, _)| fps);
        BRIDGE.fps_cap.store(cap, Ordering::Relaxed);
        BRIDGE
            .vision_preset
            .store(self.cfg.vision_preset, Ordering::Relaxed);
        BRIDGE
            .vision_strength_bits
            .store(self.cfg.vision_strength.to_bits(), Ordering::Relaxed);
        BRIDGE
            .postfx_exposure_bits
            .store(self.cfg.vision_exposure.to_bits(), Ordering::Relaxed);
        BRIDGE
            .postfx_contrast_bits
            .store(self.cfg.vision_contrast.to_bits(), Ordering::Relaxed);
        BRIDGE
            .postfx_saturation_bits
            .store(self.cfg.vision_saturation.to_bits(), Ordering::Relaxed);
        BRIDGE
            .timescale_bits
            .store(self.timescale.to_bits(), Ordering::Relaxed);
        BRIDGE
            .bullet_time_on_aim
            .store(self.bullet_time_on_aim, Ordering::Relaxed);
        BRIDGE
            .bullet_time_scale_bits
            .store(self.bullet_time_scale.to_bits(), Ordering::Relaxed);
        if (self.timescale - 1.0).abs() > 0.005 || self.bullet_time_on_aim {
            BRIDGE.timescale_engaged.store(true, Ordering::Release);
        }
        BRIDGE
            .overlay_active
            .store(self.has_visible_hud(), Ordering::Release);
    }

    pub fn current_postfx(&self) -> PostFxParams {
        PostFxParams {
            mode: self.cfg.vision_preset as u32,
            strength: self.cfg.vision_strength,
            exposure: self.cfg.vision_exposure,
            contrast: self.cfg.vision_contrast,
            saturation: self.cfg.vision_saturation,
            time_sec: self.start_time.elapsed().as_secs_f32(),
            _pad0: 0.0,
            _pad1: 0.0,
        }
    }

    /// Hot-reloads `menyooConfig.ini`, `rvas.json`, `Favourites.ini`, and `Sounds/*.wav`
    /// without restarting the game (`Ctrl+F7`).
    pub fn hot_reload_all(&mut self) {
        if self.freeze_world_photo || hook::photo_freeze_active() {
            self.push_toast("Menyoo Hot-Reload", "Deferred", "Turn off Freeze World and resume gameplay before reloading RVAs.", Duration::from_secs(4), false);
            return;
        }
        if hook::camera_teardown_pending() {
            self.push_toast("Menyoo Hot-Reload", "Deferred", "Turn off First-Person/Detached Cam and reset FOV, then resume gameplay.", Duration::from_secs(4), false);
            return;
        }
        if crate::native_fitness::skin_busy() {
            self.push_toast("Menyoo Hot-Reload", "Deferred", "Model streaming or swap pending; resume gameplay.", Duration::from_secs(4), false);
            return;
        }
        if hook::scene_load_busy() {
            self.push_toast("Menyoo Hot-Reload", "Deferred", "Spooner object request pending; resume gameplay.", Duration::from_secs(4), false);
            return;
        }
        if hook::actor_spawn_busy() {
            self.push_toast("Menyoo Hot-Reload", "Deferred", "Vehicle/NPC streaming or queue pending; resume gameplay.", Duration::from_secs(4), false);
            return;
        }
        if hook::saved_vehicle_effects_active() {
            self.push_toast("Menyoo Hot-Reload", "Deferred", "Release Saved Vehicle Effects in Saved Vehicles; resume gameplay for restoration.", Duration::from_secs(4), false);
            return;
        }
        if hook::protection_teardown_pending() {
            self.push_toast("Menyoo Hot-Reload", "Deferred", "Disable God Mode, individual proofs, No Ragdoll and Seatbelt; resume gameplay for restoration.", Duration::from_secs(4), false);
            return;
        }
        if hook::armory_teardown_pending() {
            self.push_toast("Menyoo Hot-Reload", "Deferred", "Disable Infinite Ammo, No Reload and No Weapon Degradation; resume gameplay for release.", Duration::from_secs(4), false);
            return;
        }
        if hook::fuel_rate_teardown_pending() {
            self.push_toast("Menyoo Hot-Reload", "Deferred", "Reset Fuel Burn Rate to 1x; resume gameplay for restoration.", Duration::from_secs(4), false);
            return;
        }
        if hook::grip_teardown_pending() {
            self.push_toast("Menyoo Hot-Reload", "Deferred", "Reset Grip Multiplier to 1x and disable Drift; resume gameplay for release.", Duration::from_secs(4), false);
            return;
        }
        if hook::damage_teardown_pending() {
            self.push_toast("Menyoo Hot-Reload", "Deferred", "Turn off One-Hit Kill and reset Damage Multiplier to 1x; resume gameplay for restoration.", Duration::from_secs(4), false);
            return;
        }
        if hook::visibility_teardown_pending() || hook::local_freeze_teardown_pending() {
            self.push_toast("Menyoo Hot-Reload", "Deferred", "Disable Invisible, First-Person hiding, No-Clip and Vehicle Freeze; resume gameplay for release.", Duration::from_secs(4), false);
            return;
        }
        self.cfg = MenyooConfig::load(&self.stuff_dir);
        self.rvas = RvaTable::load(&self.stuff_dir);
        hook::refresh_rvas(&self.rvas);
        if !hook::is_installed()
            && self.rvas.loaded
            && self.rvas.main_tick_callsite != 0
            && let Some(base) = crate::auto_detect_title_image_base(&self.rvas)
        {
            crate::set_title_image_base(base);
        }
        self.live_vehicles_scanned = false;
        self.live_vehicles_named = false;
        self.live_props_scanned = false;
        self.live_peds_scanned = false;
        self.live_weapons_scanned = false;
        self.live_weapons_named = false;
        self.live_attachments_scanned = false;
        self.live_weathers_scanned = false;
        self.favourite_coords = trainer::load_favourites(&self.stuff_dir);
        self.custom_themes = trainer::list_custom_themes(&self.stuff_dir);
        self.saved_vehicles = trainer::list_saved_vehicles(&self.stuff_dir);
        self.spooner_scenes = trainer::list_spooner_scenes(&self.stuff_dir);
        self.saved_outfits = trainer::list_saved_outfits(&self.stuff_dir);
        sound::set_enabled(self.cfg.sound_enabled);
        sound::set_volume(self.cfg.sound_volume);
        sound::load_custom_bank(&self.stuff_dir.join("Sounds"));
        self.sync_bridge();
        self.sync_hook_loops();
        let n = self.rvas.populated_count();
        self.push_toast(
            "Menyoo Hot-Reload",
            "Ctrl+F7 Live Reload",
            &format!("Reloaded INI, Favourites, Themes & {n} RVAs."),
            Duration::from_secs(4),
            true,
        );
    }

    /// Synchronizes all active continuous main-thread trainer loops into a single lock-free `u64` mask.
    pub fn sync_hook_loops(&self) {
        let mut mask = 0u64;
        if self.player_invincible { mask |= hook::LOOP_PLAYER_GOD; }
        if self.player_never_wanted { mask |= hook::LOOP_NEVER_WANTED; }
        if self.veh_auto_repair { mask |= hook::LOOP_VEH_AUTO_REPAIR; }
        if self.veh_invincible { mask |= hook::LOOP_VEH_GOD; }
        if self.veh_rainbow { mask |= hook::LOOP_VEH_RAINBOW; }
        if self.wep_explosive { mask |= hook::LOOP_EXPLOSIVE_AMMO; }
        if self.wep_fire { mask |= hook::LOOP_FIRE_AMMO; }
        if self.wep_explosive_melee { mask |= hook::LOOP_EXPLOSIVE_MELEE; }
        if self.player_super_jump { mask |= hook::LOOP_SUPER_JUMP; }
        if self.player_no_ragdoll { mask |= hook::LOOP_NO_RAGDOLL; }
        if self.freecam_enabled { mask |= hook::LOOP_FREECAM_NOCLIP; }
        if self.player_super_run { mask |= hook::LOOP_SUPER_RUN; }
        if self.veh_horn_boost { mask |= hook::LOOP_VEH_HORN_BOOST; }
        if self.veh_fly { mask |= hook::LOOP_VEH_FLY; }
        if self.player_auto_clean { mask |= hook::LOOP_AUTO_CLEAN; }
        if self.jump_around { mask |= hook::LOOP_JUMP_AROUND; }
        if self.player_invisible { mask |= hook::LOOP_INVISIBLE; }
        if self.player_seatbelt { mask |= hook::LOOP_SEATBELT; }
        if self.player_ignored { mask |= hook::LOOP_IGNORED_BY_ALL; }
        if self.wep_inf_ammo { mask |= hook::LOOP_INF_AMMO; }
        if self.wep_no_reload { mask |= hook::LOOP_NO_RELOAD; }
        if self.wep_one_hit { mask |= hook::LOOP_ONE_HIT_KILL; }
        if (self.wep_damage_mult - 1.0).abs() > 0.05 { mask |= hook::LOOP_DAMAGE_MULT; }
        if self.meteor_shower { mask |= hook::LOOP_METEOR_SHOWER; }
        if self.spooner_mode { mask |= hook::LOOP_SPOONER_MODE; }
        if self.player_inf_stamina { mask |= hook::LOOP_INF_STAMINA; }
        if self.veh_weapons { mask |= hook::LOOP_VEH_WEAPONS; }
        if self.veh_power_mult > 1.05 { mask |= hook::LOOP_VEH_POWER; }
        if self.fun_gun_mode != 0 { mask |= hook::LOOP_FUN_GUN; }
        if self.bodyguard_follow && hook::bodyguard_count() > 0 { mask |= hook::LOOP_BODYGUARD_FOLLOW; }
        if hook::spooner_hud_snapshot().attached { mask |= hook::LOOP_SPOONER_ATTACH; }
        if self.player_inf_cores_special { mask |= hook::LOOP_INF_CORES_SPECIAL; }
        if self.veh_inf_fuel { mask |= hook::LOOP_VEH_INF_FUEL; }
        if self.player_no_witnesses { mask |= hook::LOOP_NO_WITNESSES; }
        if self.player_one_shot_npcs { mask |= hook::LOOP_ONE_SHOT_NPCS; }
        if self.wep_no_degradation { mask |= hook::LOOP_NO_WEP_DEGRADATION; }
        if self.player_never_drown { mask |= hook::LOOP_NEVER_DROWN; }
        if self.player_bulletproof_in_veh { mask |= hook::LOOP_BULLETPROOF_IN_VEH; }
        if self.veh_car_jump { mask |= hook::LOOP_VEH_CAR_JUMP; }
        if self.veh_super_brake { mask |= hook::LOOP_VEH_SUPER_BRAKE; }
        if self.veh_sticky_tires { mask |= hook::LOOP_VEH_STICKY_TIRES; }
        if self.veh_rainbow_neon { mask |= hook::LOOP_VEH_RAINBOW_NEON; }
        if self.veh_auto_flip { mask |= hook::LOOP_VEH_AUTO_FLIP; }
        if self.veh_invisible { mask |= hook::LOOP_VEH_INVISIBLE; }
        if self.veh_frozen { mask |= hook::LOOP_VEH_FREEZE; }
        if hook::bodyguard_count() > 0 || hook::attacker_count() > 0 { mask |= hook::LOOP_PED_SQUAD_AI; }
        if self.ped_riot_mode { mask |= hook::LOOP_PED_RIOT; }
        if self.black_hole_mode { mask |= hook::LOOP_BLACK_HOLE; }
        if self.veh_drive_on_water { mask |= hook::LOOP_VEH_DRIVE_ON_WATER; }
        if self.veh_super_downforce { mask |= hook::LOOP_VEH_SUPER_DOWNFORCE; }
        if self.veh_ramp_plow { mask |= hook::LOOP_VEH_RAMP_PLOW; }
        if self.wep_aimbot { mask |= hook::LOOP_AIMBOT; }
        if self.player_drunk_mode { mask |= hook::LOOP_DRUNK_MODE; }
        if self.player_super_swim { mask |= hook::LOOP_SUPER_SWIM; }
        if self.anti_grav_traffic { mask |= hook::LOOP_ANTI_GRAV_TRAFFIC; }
        if self.rainbow_traffic { mask |= hook::LOOP_RAINBOW_TRAFFIC; }
        hook::set_loop_mask(mask);

        // Preserve runtime-toggled dynamic extended bits (Carry/Ride/Tow/Portal/FOV/Rope/TaskSeq) while syncing UI bits!
        const DYNAMIC_EX_BITS: u64 = hook::LOOP_EX_CARRY_PED
            | hook::LOOP_EX_ANIMAL_RIDE
            | hook::LOOP_EX_VEH_TOW_MAGNET
            | hook::LOOP_EX_PORTAL_TELEPORT
            | hook::LOOP_EX_CAM_FOV_LOCK
            | hook::LOOP_EX_ROPE_TETHER
            | hook::LOOP_EX_SPOONER_TASK_SEQ
            | hook::LOOP_EX_SIX_STAR_LOCK;
        let mut mask_ex = hook::active_loop_mask_ex() & DYNAMIC_EX_BITS;
        if self.player_breathe_fire { mask_ex |= hook::LOOP_EX_BREATHE_FIRE; }
        if self.player_ghost_rider { mask_ex |= hook::LOOP_EX_GHOST_RIDER; }
        if self.player_forcefield { mask_ex |= hook::LOOP_EX_FORCEFIELD; }
        if self.player_parachute_glide { mask_ex |= hook::LOOP_EX_PARACHUTE_GLIDE; }
        if self.player_scuba_dive { mask_ex |= hook::LOOP_EX_SCUBA_DIVE; }
        if self.player_eagle_eye { mask_ex |= hook::LOOP_EX_EAGLE_EYE; }
        if self.player_inf_armor { mask_ex |= hook::LOOP_EX_INF_ARMOR; }
        if self.veh_slam_z.abs() > 0.01 { mask_ex |= hook::LOOP_EX_VEH_SLAM_STANCE; }
        if self.wep_triggerbot { mask_ex |= hook::LOOP_EX_TRIGGERBOT; }
        if self.wep_tranq_rounds { mask_ex |= hook::LOOP_EX_TRANQ_ROUNDS; }
        if self.player_hand_flame_ptfx { mask_ex |= hook::LOOP_EX_PTFX_HAND_FLAME; }
        if self.veh_wheel_fire_ptfx { mask_ex |= hook::LOOP_EX_PTFX_WHEEL_FIRE; }
        if self.veh_slipstream { mask_ex |= hook::LOOP_EX_VEH_SLIPSTREAM; }
        if self.player_no_open_carry_panic { mask_ex |= hook::LOOP_EX_NO_OPEN_CARRY_PANIC; }
        if self.cam_fov_deg > 10.0 { mask_ex |= hook::LOOP_EX_CAM_FOV_LOCK; }
        if self.first_person_mode { mask_ex |= hook::LOOP_EX_FIRST_PERSON; }
        if self.detached_cam_mode { mask_ex |= hook::LOOP_EX_DETACHED_CAM; }
        if self.mayhem_traffic { mask_ex |= hook::LOOP_EX_MAYHEM_TRAFFIC; }
        if self.hulk_slam_loop { mask_ex |= hook::LOOP_EX_HULK_SLAM; }
        if self.grapple_pull_mode { mask_ex |= hook::LOOP_EX_GRAPPLE_PULL; }
        if self.freeze_world_photo { mask_ex |= hook::LOOP_EX_FREEZE_WORLD; }
        if self.disable_all_npcs { mask_ex |= hook::LOOP_EX_DISABLE_NPCS; }
        if self.disable_all_traffic { mask_ex |= hook::LOOP_EX_DISABLE_TRAFFIC; }
        hook::set_loop_mask_ex(mask_ex);
        hook::set_first_person_params(
            self.fp_eye_z,
            self.fp_fwd_off,
            self.fp_fov_deg,
            self.fp_hide_ped,
            self.fp_veh_mode,
        );

        hook::set_explosion_tag(EXPLOSION_TAGS[self.explosion_tag_idx % EXPLOSION_TAGS.len()].0);
        hook::set_veh_max_speed(self.veh_max_speed);
        hook::set_veh_slam_z(self.veh_slam_z);
        hook::set_noclip_speed(self.noclip_speed);
        hook::set_weapon_damage_mult(self.wep_damage_mult);
        hook::set_veh_power_mult(self.veh_power_mult);
        hook::set_fun_gun_mode(self.fun_gun_mode as u32);
        hook::set_water_plane_z(self.water_plane_z);
        hook::set_autopilot_speed(self.autopilot_speed);
        hook::set_autopilot_style(self.autopilot_style);
        self.sync_default_ped_gear();
    }

    fn rescan_live_attachments(&mut self, silent: bool) {
        let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
        if base == 0 {
            if !silent {
                self.push_toast("Weapon Attachments", "Preview Mode", "Launch game to scan live Sandbox Engine attachments.", Duration::from_secs(3), false);
            }
            return;
        }
        static ATT_SCAN_IN_FLIGHT: AtomicBool = AtomicBool::new(false);
        if ATT_SCAN_IN_FLIGHT.swap(true, Ordering::AcqRel) {
            return;
        }
        self.live_attachments_scanned = true;
        let rvas = self.rvas.clone();
        let _ = std::thread::Builder::new()
            .name("menyoo-dx12-att-scan".into())
            .spawn(move || {
                let scanned = trainer::scan_live_weapon_attachments(base, &rvas);
                let n = scanned.len();
                ATT_SCAN_IN_FLIGHT.store(false, Ordering::Release);
                super::with_state_mut(|s| {
                    s.live_attachments = scanned;
                    s.live_attachments_scanned = n > 0;
                    if !silent {
                        s.push_toast(
                            "Armory",
                            "LIVE Attachments",
                            &format!("Discovered {n} weapon attachments & components from RAM!"),
                            Duration::from_secs(4),
                            n > 0,
                        );
                    }
                    s.dirty = true;
                });
            });
    }

    fn rescan_live_outfits(&mut self, silent: bool) {
        let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
        if base == 0 {
            if !silent {
                self.push_toast("Wardrobe", "Preview Mode", "Launch game to scan live MetaPed Story outfits.", Duration::from_secs(3), false);
            }
            return;
        }
        static OUTFIT_SCAN_IN_FLIGHT: AtomicBool = AtomicBool::new(false);
        if OUTFIT_SCAN_IN_FLIGHT.swap(true, Ordering::AcqRel) {
            return;
        }
        self.live_outfits_scanned = true;
        let rvas = self.rvas.clone();
        let _ = std::thread::Builder::new()
            .name("menyoo-dx12-outfit-scan".into())
            .spawn(move || {
                let scanned = trainer::scan_live_player_outfits(base, &rvas);
                let n = scanned.len();
                OUTFIT_SCAN_IN_FLIGHT.store(false, Ordering::Release);
                super::with_state_mut(|s| {
                    s.live_outfits = scanned;
                    s.live_outfits_scanned = n > 0;
                    if !silent {
                        s.push_toast(
                            "Wardrobe",
                            "MetaPed Outfits",
                            &format!("Discovered {n} live Story Mode outfits from g_MetaPedOutfitStore!"),
                            Duration::from_secs(4),
                            n > 0,
                        );
                    }
                    s.dirty = true;
                });
            });
    }

    /// Returns `(hash32, name)` for the currently selected firearm used to arm Defenders, Attackers & Gang Wars.
    pub fn selected_ped_weapon(&self) -> (u32, String) {
        let mut firearms: Vec<&WeaponCatalogEntry> = self
            .live_weapons
            .iter()
            .filter(|w| w.is_firearm && w.cat_direct_ok)
            .collect();
        if firearms.is_empty() {
            firearms = self.live_weapons.iter().filter(|w| w.is_firearm).collect();
        }
        if firearms.is_empty() {
            firearms = self.live_weapons.iter().collect();
        }
        if let Some(w) = firearms.get(self.ped_weapon_idx % firearms.len().max(1)) {
            (w.hash32, w.name.clone())
        } else {
            (0, "Default Firearm".into())
        }
    }

    /// Syncs the active default NPC weapon & ped model hash into `hook.rs` (for Fun Gun Ped Spawners!).
    pub fn sync_default_ped_gear(&self) {
        let (wep_hash, _) = self.selected_ped_weapon();
        if wep_hash != 0 {
            hook::set_default_ped_weapon(wep_hash);
        }
        if let Some(p) = self.live_peds.first() {
            hook::set_default_ped_model(p.hash64);
        }
    }

    fn rescan_live_weathers(&mut self, silent: bool) {
        let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
        if base == 0 {
            if !silent {
                self.push_toast("Weather Options", "Preview Mode", "Launch game to scan live Sandbox Engine weathers.", Duration::from_secs(3), false);
            }
            return;
        }
        let scanned = trainer::scan_live_weather_catalog(base, &self.rvas);
        let n = scanned.len();
        self.live_weathers = scanned;
        self.live_weathers_scanned = n > 0;
        if !silent {
            self.push_toast(
                "Weather Options",
                "LIVE Weather Catalog",
                &format!("Discovered {n} real Sandbox Engine weather types from RAM!"),
                Duration::from_secs(4),
                n > 0,
            );
        }
        self.dirty = true;
    }

    fn rescan_live_peds(&mut self, silent: bool) {
        let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
        if base == 0 {
            if !silent {
                self.push_toast("Ped Spawner", "Preview Mode", "Launch game to scan live ped table.", Duration::from_secs(3), false);
            }
            return;
        }
        static PED_SCAN_IN_FLIGHT: AtomicBool = AtomicBool::new(false);
        if PED_SCAN_IN_FLIGHT.swap(true, Ordering::AcqRel) {
            return;
        }
        self.live_peds_scanned = true;
        let rvas = self.rvas.clone();
        let _ = std::thread::Builder::new()
            .name("menyoo-dx12-ped-scan".into())
            .spawn(move || {
                let scanned = trainer::scan_live_ped_catalog(base, &rvas);
                let n = scanned.len();
                PED_SCAN_IN_FLIGHT.store(false, Ordering::Release);
                super::with_state_mut(|s| {
                    s.live_peds = scanned;
                    s.live_peds_scanned = n > 0;
                    s.sync_default_ped_gear();
                    if !silent {
                        s.push_toast(
                            "Ped & Bodyguard Spawner",
                            "LIVE Ped Catalog",
                            &format!("Discovered {n} real Sandbox Engine ped models from RAM!"),
                            Duration::from_secs(4),
                            n > 0,
                        );
                    }
                    s.dirty = true;
                });
            });
    }

    fn rescan_live_props(&mut self, silent: bool) {
        let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
        if base == 0 {
            if !silent {
                self.push_toast("Object Spooner", "Preview Mode", "Launch game to scan live prop table.", Duration::from_secs(3), false);
            }
            return;
        }
        static PROP_SCAN_IN_FLIGHT: AtomicBool = AtomicBool::new(false);
        if PROP_SCAN_IN_FLIGHT.swap(true, Ordering::AcqRel) {
            return;
        }
        self.live_props_scanned = true;
        let rvas = self.rvas.clone();
        let _ = std::thread::Builder::new()
            .name("menyoo-dx12-prop-scan".into())
            .spawn(move || {
                let scanned = trainer::scan_live_prop_catalog(base, &rvas);
                let n = scanned.len();
                PROP_SCAN_IN_FLIGHT.store(false, Ordering::Release);
                super::with_state_mut(|s| {
                    s.live_props = scanned;
                    s.live_props_scanned = n > 0;
                    if !silent {
                        s.push_toast(
                            "Object Spooner",
                            "LIVE Prop Catalog",
                            &format!("Discovered {n} real Sandbox Engine props directly from RAM!"),
                            Duration::from_secs(4),
                            n > 0,
                        );
                    }
                    s.dirty = true;
                });
            });
    }

    fn rescan_live_weapons(&mut self, silent: bool, give_all_after: bool) {
        let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
        if base == 0 {
            if !silent {
                self.push_toast("Weapon Options", "Preview Mode", "Launch game to scan live Sandbox Engine arsenal.", Duration::from_secs(3), false);
            }
            return;
        }
        static WEP_SCAN_IN_FLIGHT: AtomicBool = AtomicBool::new(false);
        if WEP_SCAN_IN_FLIGHT.swap(true, Ordering::AcqRel) {
            return;
        }
        self.live_weapons_scanned = true;
        let rvas = self.rvas.clone();
        let _ = std::thread::Builder::new()
            .name("menyoo-dx12-wep-scan".into())
            .spawn(move || {
                let scanned = trainer::scan_live_weapon_catalog(base, &rvas);
                let n = scanned.len();
                let direct_items: Vec<(u32, u32, u32)> = scanned
                    .iter()
                    .filter(|w| w.cat_direct_ok)
                    .map(|w| (w.hash32, w.award_hash32, w.ammo_award_hash32))
                    .collect();
                let items: Vec<(u32, u32, u32)> = if !direct_items.is_empty() {
                    direct_items
                } else {
                    scanned
                        .iter()
                        .filter(|w| w.in_inv_db)
                        .map(|w| (w.hash32, w.award_hash32, w.ammo_award_hash32))
                        .collect()
                };
                WEP_SCAN_IN_FLIGHT.store(false, Ordering::Release);
                super::with_state_mut(|s| {
                    let named = scanned.iter().any(|w| !w.name.contains("[0x"));
                    s.live_weapons = scanned;
                    s.live_weapons_scanned = n > 0;
                    s.live_weapons_named = named;
                    s.sync_default_ped_gear();
                    if give_all_after && !items.is_empty() {
                        if hook::enqueue_give_weapon_list(&items) {
                            s.push_toast(
                                "Armory",
                                "Give All Weapons",
                                &format!("Granting {n} discovered Sandbox Engine weapons smoothly!"),
                                Duration::from_secs(4),
                                true,
                            );
                        } else {
                            s.push_toast("Weapon Options", "Hook Off", "Enable Main-Thread Hook in RVA Inspector first.", Duration::from_secs(4), false);
                        }
                    } else if !silent {
                        s.push_toast(
                            "Armory",
                            "LIVE Weapon Catalog",
                            &format!("Discovered {n} Sandbox Engine weapons directly from RAM!"),
                            Duration::from_secs(4),
                            n > 0,
                        );
                    }
                    s.dirty = true;
                });
            });
    }

    /// Cross-names `rvas.builtin_vehicles` from resolved `live_vehicles` by `hash64`
    /// so Built-In Cheat Vehicles display their real localized Sandbox Engine Make + Model names!
    pub fn sync_builtin_vehicle_names(&mut self) {
        if self.live_vehicles.is_empty() || self.rvas.builtin_vehicles.is_empty() {
            return;
        }
        for b in &mut self.rvas.builtin_vehicles {
            if let Some(live) = self.live_vehicles.iter().find(|v| v.hash64 == b.hash64)
                && !live.name.contains("[0x")
            {
                b.name = live.name.clone();
            }
        }
    }

    /// Applies pre-scanned catalogs (e.g. from live verification probe) directly into UI state.
    pub fn apply_probed_catalogs(
        &mut self,
        vehs: Vec<CheatVehicleEntry>,
        props: Vec<PropCatalogEntry>,
        weps: Vec<WeaponCatalogEntry>,
        weathers: Vec<WeatherCatalogEntry>,
        peds: Vec<PedCatalogEntry>,
    ) {
        if !vehs.is_empty() {
            self.live_vehicles_named = vehs.iter().any(|v| !v.name.contains("[0x"));
            self.live_vehicles = vehs;
            self.live_vehicles_scanned = true;
            self.sync_builtin_vehicle_names();
        }
        if !props.is_empty() {
            self.live_props = props;
            self.live_props_scanned = true;
        }
        if !weps.is_empty() {
            self.live_weapons_named = weps.iter().any(|w| !w.name.contains("[0x"));
            self.live_weapons = weps;
            self.live_weapons_scanned = true;
        }
        if !weathers.is_empty() {
            self.live_weathers = weathers;
            self.live_weathers_scanned = true;
        }
        if !peds.is_empty() {
            self.live_peds = peds;
            self.live_peds_scanned = true;
        }
        self.sync_default_ped_gear();
        self.dirty = true;
    }

    fn rescan_live_vehicles(&mut self, silent: bool) {
        let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
        if base == 0 {
            if !silent {
                self.push_toast("Vehicle Spawner", "Preview Mode", "Launch game to scan live vehicle table.", Duration::from_secs(3), false);
            }
            return;
        }
        // Always spawn on a background worker thread so we NEVER block the D3D12 Present thread!
        static SCAN_IN_FLIGHT: AtomicBool = AtomicBool::new(false);
        if SCAN_IN_FLIGHT.swap(true, Ordering::AcqRel) {
            return;
        }
        self.live_vehicles_scanned = true;
        let rvas = self.rvas.clone();
        let _ = std::thread::Builder::new()
            .name("menyoo-dx12-veh-scan".into())
            .spawn(move || {
                let scanned = trainer::scan_live_vehicle_catalog(base, &rvas);
                let n = scanned.len();
                SCAN_IN_FLIGHT.store(false, Ordering::Release);
                super::with_state_mut(|s| {
                    let named = scanned.iter().any(|v| !v.name.contains("[0x"));
                    s.live_vehicles = scanned;
                    s.live_vehicles_scanned = n > 0;
                    s.live_vehicles_named = named;
                    s.sync_builtin_vehicle_names();
                    if !silent {
                        s.push_toast(
                            "Vehicle Spawner",
                            "LIVE Catalog",
                            &format!("Discovered {n} vehicles directly from Sandbox Engine RAM!"),
                            Duration::from_secs(4),
                            n > 0,
                        );
                    }
                    s.dirty = true;
                });
            });
    }

    pub fn open_text_prompt(&mut self, kind: TextPromptKind) {
        let (title, hint, initial) = match kind {
            TextPromptKind::VehicleSearch => (
                "Search Vehicle Spawner",
                "Type partial vehicle name (leave blank to show all)",
                self.vehicle_search.clone(),
            ),
            TextPromptKind::WeaponSearch => (
                "Search Weapon Arsenal",
                "Type partial weapon name or hash (leave blank to show all)",
                self.weapon_search.clone(),
            ),
            TextPromptKind::PropSearch => (
                "Search Object Spooner Props",
                "Type partial prop name or hash (leave blank to show all)",
                self.prop_search.clone(),
            ),
            TextPromptKind::PedSearch => (
                "Search Ped & Bodyguard Models",
                "Type partial ped name or hash (leave blank to show all)",
                self.ped_search.clone(),
            ),
            TextPromptKind::SpawnHash64 => (
                "Spawn Custom 64-Bit Model Hash",
                "Enter hex hash64 (e.g. 0x1122334455667788)",
                "0x".into(),
            ),
            TextPromptKind::SpoonerPropHash64 => (
                "Spooner: Spawn Custom Prop Hash64",
                "Enter hex 64-bit prop model hash (auto-streams & places ahead)",
                "0x".into(),
            ),
            TextPromptKind::CustomCoords => (
                "Enter Custom X, Y, Z Coordinates",
                "Comma-separated floats (e.g. 1420.0, -1840.0, 12.5)",
                format!(
                    "{:.1}, {:.1}, {:.1}",
                    self.custom_coords[0], self.custom_coords[1], self.custom_coords[2]
                ),
            ),
            TextPromptKind::FavouriteName => (
                "Save Location to Favourites.ini",
                "Enter bookmark name for current custom XYZ",
                format!("Vice Spot #{}", self.favourite_coords.len() + 1),
            ),
            TextPromptKind::SaveCustomTheme => (
                "Save Custom Theme (.ini)",
                "Saved to menyooStuff/Themes/<name>.ini",
                "My Vice Theme".into(),
            ),
            TextPromptKind::SaveCustomVehicle => (
                "Save Custom Vehicle Preset (.json)",
                "Saved to menyooStuff/Vehicles/<name>.json",
                format!("Vice Ride #{}", self.saved_vehicles.len() + 1),
            ),
            TextPromptKind::SaveSpoonerScene => (
                "Save Object Spooner Scene (.json)",
                "Saved to menyooStuff/Spooner/<name>.json",
                format!("Metro Map #{}", self.spooner_scenes.len() + 1),
            ),
            TextPromptKind::SaveOutfit => (
                "Save Wardrobe Outfit (.json)",
                "Saved to menyooStuff/Outfits/<name>.json",
                format!("Vice Outfit #{}", self.saved_outfits.len() + 1),
            ),
            TextPromptKind::CustomPlate => (
                "Custom License Plate Tag (Max 8 Chars)",
                "Persisted with Saved Custom Vehicles (e.g. VICE6, MENYOO)",
                self.veh_plate_text.clone(),
            ),
            TextPromptKind::ApplyOutfitById => (
                "Apply Outfit by Numeric ID / Hash",
                "Enter outfit index (e.g. 15 or #60), hex hash (0x9859C3DD), or name",
                format!("{}", self.active_outfit_idx),
            ),
            TextPromptKind::SkinSearch => (
                "Search Playable Ped Skins",
                "Filter skins by name or hex hash (leave empty to show all)",
                self.skin_search.clone(),
            ),
            TextPromptKind::CustomSkinHash => (
                "Become Skin by Hash / Name",
                "Enter 64-bit hex hash (0x...) or name from the live ped catalog",
                String::new(),
            ),
        };
        self.text_prompt = Some(TextPrompt {
            kind,
            title: title.into(),
            hint: hint.into(),
            buffer: initial,
        });
        BRIDGE.overlay_active.store(true, Ordering::Release);
        self.dirty = true;
    }

    /// Processes keyboard typing while a `TextPrompt` modal is active.
    pub fn handle_text_input(
        &mut self,
        ch: Option<char>,
        backspace: bool,
        confirm: bool,
        cancel: bool,
    ) {
        if cancel {
            self.text_prompt = None;
            sound::play(MenuSound::Back);
            self.dirty = true;
            return;
        }
        if confirm {
            if let Some(prompt) = self.text_prompt.take() {
                self.commit_text_prompt(prompt);
                self.dirty = true;
            }
            return;
        }
        if let Some(p) = self.text_prompt.as_mut() {
            if backspace {
                if p.buffer.pop().is_some() {
                    sound::play(MenuSound::NavLeftRight);
                    self.dirty = true;
                }
            } else if let Some(c) = ch
                && p.buffer.len() < 48
            {
                p.buffer.push(c);
                sound::play(MenuSound::NavUpDown);
                self.dirty = true;
            }
        }
    }

    fn commit_text_prompt(&mut self, prompt: TextPrompt) {
        let val = prompt.buffer.trim();
        match prompt.kind {
            TextPromptKind::VehicleSearch => {
                self.vehicle_search = val.to_owned();
                self.current_op = 0;
                self.clamp_selection(true);
                sound::play(MenuSound::Select);
                self.push_toast(
                    "Vehicle Search",
                    "Filter Updated",
                    if val.is_empty() { "Showing all vehicles." } else { val },
                    Duration::from_secs(3),
                    false,
                );
            }
            TextPromptKind::WeaponSearch => {
                self.weapon_search = val.to_owned();
                self.current_op = 0;
                self.clamp_selection(true);
                sound::play(MenuSound::Select);
                self.push_toast(
                    "Weapon Search",
                    "Filter Updated",
                    if val.is_empty() { "Showing all weapons." } else { val },
                    Duration::from_secs(3),
                    false,
                );
            }
            TextPromptKind::PropSearch => {
                self.prop_search = val.to_owned();
                self.current_op = 0;
                self.clamp_selection(true);
                sound::play(MenuSound::Select);
                self.push_toast(
                    "Spooner Search",
                    "Filter Updated",
                    if val.is_empty() { "Showing all props." } else { val },
                    Duration::from_secs(3),
                    false,
                );
            }
            TextPromptKind::PedSearch => {
                self.ped_search = val.to_owned();
                self.current_op = 0;
                self.clamp_selection(true);
                sound::play(MenuSound::Select);
                self.push_toast(
                    "Ped Search",
                    "Filter Updated",
                    if val.is_empty() { "Showing all peds." } else { val },
                    Duration::from_secs(3),
                    false,
                );
            }
            TextPromptKind::SpawnHash64 => {
                let hex = val.strip_prefix("0x").or_else(|| val.strip_prefix("0X")).unwrap_or(val);
                if let Ok(h) = u64::from_str_radix(hex, 16) {
                    if hook::enqueue(MainThreadCmd::SpawnVehicleHash64 {
                        hash64: h,
                        keep_prev: self.cfg.keep_spawned_vehicles,
                        warp_inside: self.cfg.spawn_inside_vehicle,
                    }) {
                        sound::play(MenuSound::Select);
                        self.push_toast("Vehicle Spawner", "Queued", &format!("Vehicle request 0x{h:016X}; waiting for verification."), Duration::from_secs(3), false);
                    } else {
                        sound::play(MenuSound::Error);
                        self.push_toast("Vehicle Spawner", "Hook Off", "Enable Main-Thread Hook in RVA Inspector first.", Duration::from_secs(4), false);
                    }
                } else {
                    sound::play(MenuSound::Error);
                    self.push_toast("Vehicle Spawner", "Invalid Hash", "Use 64-bit hex like 0x1122334455667788.", Duration::from_secs(3), false);
                }
            }
            TextPromptKind::SpoonerPropHash64 => {
                let hex = val.strip_prefix("0x").or_else(|| val.strip_prefix("0X")).unwrap_or(val);
                if let Ok(h) = u64::from_str_radix(hex, 16) {
                    if hook::enqueue(MainThreadCmd::SpoonerSpawnProp {
                        hash64: h,
                        dynamic: self.spooner_dynamic,
                        invincible: self.spooner_invincible,
                    }) {
                        sound::play(MenuSound::Select);
                        self.push_toast("Object Spooner", "LIVE Prop", &format!("Streaming & placing prop 0x{h:016X}"), Duration::from_secs(3), true);
                    } else {
                        sound::play(MenuSound::Error);
                        self.push_toast("Object Spooner", "Hook Off", "Enable Main-Thread Hook in RVA Inspector first.", Duration::from_secs(4), false);
                    }
                } else {
                    sound::play(MenuSound::Error);
                    self.push_toast("Object Spooner", "Invalid Hash", "Enter a 64-bit hex model hash.", Duration::from_secs(3), false);
                }
            }
            TextPromptKind::CustomCoords => {
                let nums: Vec<f32> = val
                    .split(|c: char| c == ',' || c.is_whitespace())
                    .filter(|s| !s.is_empty())
                    .filter_map(|s| s.parse::<f32>().ok())
                    .collect();
                if let [x, y, z] = nums[..] && x.is_finite() && y.is_finite() && z.is_finite() {
                    self.custom_coords = [x, y, z];
                    sound::play(MenuSound::Select);
                    self.push_toast("Menyoo Teleport", "Coordinates Set", &format!("{x:.1}, {y:.1}, {z:.1}"), Duration::from_secs(3), false);
                } else {
                    sound::play(MenuSound::Error);
                    self.push_toast("Menyoo Teleport", "Parse Error", "Enter 3 numbers: X, Y, Z", Duration::from_secs(3), false);
                }
            }
            TextPromptKind::FavouriteName => {
                if !val.is_empty() {
                    self.favourite_coords.push(SavedCoord {
                        name: val.to_owned(),
                        coords: self.custom_coords,
                    });
                    let _ = trainer::save_favourites(&self.stuff_dir, &self.favourite_coords);
                    sound::play(MenuSound::Select);
                    self.push_toast("Favourites.ini", "Bookmark Saved", val, Duration::from_secs(3), true);
                }
            }
            TextPromptKind::SaveCustomTheme => {
                match trainer::save_custom_theme(&self.stuff_dir, val, &self.cfg) {
                    Ok(()) => {
                        self.custom_themes = trainer::list_custom_themes(&self.stuff_dir);
                        sound::play(MenuSound::Select);
                        self.push_toast("Menyoo Themes", "Saved Custom Theme", val, Duration::from_secs(4), true);
                    }
                    Err(_) => sound::play(MenuSound::Error),
                }
            }
            TextPromptKind::SaveCustomVehicle => {
                let Some(live_hash) = hook::current_vehicle_model_for_save() else {
                    self.push_toast("Saved Vehicles", "Save refused", "Enter a verified live vehicle first; no catalog fallback.", Duration::from_secs(4), false);
                    sound::play(MenuSound::Error);
                    return;
                };
                let neon_mask = u8::from(self.veh_neon_channels[0])
                    | (u8::from(self.veh_neon_channels[1]) << 1)
                    | (u8::from(self.veh_neon_channels[2]) << 2)
                    | (u8::from(self.veh_neon_channels[3]) << 3);
                let preset = trainer::SavedCustomVehicle {
                    name: val.to_owned(),
                    hash64: live_hash,
                    primary_rgb: self.veh_custom_rgb,
                    secondary_rgb: self.veh_sec_rgb,
                    mod_kit: self.veh_mod_kit,
                    dirt_level: self.veh_dirt_level,
                    invincible: self.veh_invincible,
                    power_mult: self.veh_power_mult,
                    plate_text: self.veh_plate_text.clone(),
                    neon_channels: if !self.veh_neon_enabled { 0 } else if neon_mask != 0 { neon_mask } else { 0x0F },
                    extras_mask: self.veh_extras_mask,
                    gloss: self.veh_gloss,
                    livery: self.veh_livery,
                    fuel_rate: self.veh_fuel_rate,
                };
                match trainer::save_custom_vehicle(&self.stuff_dir, &preset) {
                    Ok(()) => {
                        self.saved_vehicles = trainer::list_saved_vehicles(&self.stuff_dir);
                        sound::play(MenuSound::Select);
                        self.push_toast("Apex Customs", "Saved Vehicle", val, Duration::from_secs(4), true);
                    }
                    Err(_) => {
                        sound::play(MenuSound::Error);
                        self.push_toast("Saved Vehicles", "Save failed", "Invalid preset fields or file could not be written.", Duration::from_secs(4), false);
                    }
                }
            }
            TextPromptKind::SaveSpoonerScene => {
                let scene = hook::export_spooner_scene(val, &self.rvas);
                let count = scene.entities.len();
                match trainer::save_spooner_scene(&self.stuff_dir, &scene) {
                    Ok(()) => {
                        self.spooner_scenes = trainer::list_spooner_scenes(&self.stuff_dir);
                        sound::play(MenuSound::Select);
                        self.push_toast(
                            "Object Spooner",
                            "Scene Saved",
                            &format!("Saved \"{val}\" ({count} entities) to menyooStuff/Spooner/"),
                            Duration::from_secs(4),
                            true,
                        );
                    }
                    Err(_) => sound::play(MenuSound::Error),
                }
            }
            TextPromptKind::SaveOutfit => {
                let outfit_handle = self
                    .live_outfits
                    .get(self.active_outfit_idx)
                    .map_or(0, |o| o.handle);
                let outfit = trainer::SavedOutfit {
                    name: val.to_owned(),
                    seed: self.wardrobe_seed,
                    outfit_handle,
                };
                match trainer::save_outfit(&self.stuff_dir, &outfit) {
                    Ok(()) => {
                        self.saved_outfits = trainer::list_saved_outfits(&self.stuff_dir);
                        sound::play(MenuSound::Select);
                        self.push_toast(
                            "Wardrobe",
                            "Outfit Saved",
                            &format!("Saved \"{val}\" (Seed #{}) to menyooStuff/Outfits/", self.wardrobe_seed),
                            Duration::from_secs(4),
                            true,
                        );
                    }
                    Err(_) => sound::play(MenuSound::Error),
                }
            }
            TextPromptKind::CustomPlate => {
                let clean: String = val
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric() || *c == ' ' || *c == '-')
                    .take(8)
                    .collect::<String>()
                    .to_ascii_uppercase();
                if !clean.is_empty() {
                    self.veh_plate_text = clean.clone();
                    sound::play(MenuSound::Select);
                    self.push_toast("Apex Customs", "Saved Build Plate Label", &format!("Saved build label set to \"{clean}\" (stored in Saved Vehicles JSON)!"), Duration::from_secs(3), true);
                }
            }
            TextPromptKind::ApplyOutfitById => {
                if let Some((matched_idx, hash32)) =
                    trainer::resolve_outfit_id_input(val, &self.live_outfits)
                {
                    if let Some(idx) = matched_idx {
                        self.active_outfit_idx = idx;
                    }
                    if hook::enqueue(MainThreadCmd::ApplyPedOutfitHandle(hash32)) {
                        sound::play(MenuSound::Select);
                        let desc = if let Some(idx) = matched_idx {
                            format!("Applied Outfit #{idx} (0x{hash32:08X})!")
                        } else {
                            format!("Applied Outfit Hash 0x{hash32:08X}!")
                        };
                        self.push_toast("Wardrobe ID", "Outfit Applied", &desc, Duration::from_secs(3), true);
                    } else {
                        sound::play(MenuSound::Error);
                    }
                } else {
                    sound::play(MenuSound::Error);
                    self.push_toast(
                        "Wardrobe ID",
                        "Invalid Outfit ID",
                        "Enter a numeric ID (0..N-1), hex hash (0x...), or outfit name.",
                        Duration::from_secs(4),
                        false,
                    );
                }
            }
            TextPromptKind::SkinSearch => {
                self.skin_search = val.to_owned();
                self.current_op = 0;
                self.clamp_selection(true);
                sound::play(MenuSound::Select);
            }
            TextPromptKind::CustomSkinHash => {
                let s = val.trim();
                let resolved = if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
                    u64::from_str_radix(hex.trim(), 16).ok().map(|h| (h, format!("0x{h:016X}")))
                } else {
                    let lo = s.to_ascii_lowercase();
                    self.live_peds
                        .iter()
                        .find(|p| p.name.to_ascii_lowercase().contains(&lo))
                        .map(|p| (p.hash64, p.name.clone()))
                };
                if let Some((hash64, label)) = resolved
                    && hash64 != 0
                {
                    if hook::enqueue(MainThreadCmd::SetPlayerSkinHash64(hash64)) {
                        sound::play(MenuSound::Select);
                        self.push_toast(
                            "Skin Changer",
                            "Swapping Skin...",
                            &format!("Model request queued: {label}."),
                            Duration::from_secs(4),
                            false,
                        );
                    } else {
                        sound::play(MenuSound::Error);
                    }
                } else {
                    sound::play(MenuSound::Error);
                    self.push_toast(
                        "Skin Changer",
                        "Skin Not Found",
                        "No matching live ped found (enter 0xHASH64 or a scanned ped name).",
                        Duration::from_secs(4),
                        false,
                    );
                }
            }
        }
    }

    /// Quick hotkeys usable even while Menyoo is closed (`Alt+H/B/V/T`).
    pub fn run_quick_hotkey(&mut self, code: u8) {
        if !self.cfg.quick_hotkeys {
            return;
        }
        let proxy = crate::is_proxy_mode();
        let has_trainer = !proxy || hook::is_installed();
        match code {
            0 if has_trainer => {
                // Alt+H: Instant Heal + Repair Vehicle!
                self.execute(Action::ReplenishPlayer, 0);
            }
            1 if !proxy => {
                // Alt+B: Toggle Bullet Time (0.35x <-> 1.00x)
                if (self.timescale - 1.0).abs() < 0.05 {
                    self.timescale = self.bullet_time_scale;
                    self.sync_bridge();
                    self.push_toast("Quick Hotkey (Alt+B)", "Bullet Time ON", &format!("{:.2}x Speed", self.timescale), Duration::from_secs(2), false);
                } else {
                    self.timescale = 1.0;
                    self.sync_bridge();
                    self.push_toast("Quick Hotkey (Alt+B)", "Bullet Time OFF", "1.00x Real-Time", Duration::from_secs(2), false);
                }
                sound::play(MenuSound::Select);
            }
            2 => {
                // Alt+V: Cycle Vision Hax Shader (100% universal across all DX12 games!)
                let next = (self.cfg.vision_preset + 1) % VISION_PRESETS.len();
                self.execute(Action::SelectVisionPreset(next), 0);
                sound::play(MenuSound::NavLeftRight);
            }
            3 if has_trainer => {
                // Alt+T: Teleport Forward +5m
                self.execute(Action::TeleportForward, 0);
                sound::play(MenuSound::Select);
            }
            _ => return,
        }
        self.dirty = true;
    }

    /// Handles classic Menyoo Mouse Support (`Menu::bit_mouse`) in `1920x1080` canvas coords.
    pub fn handle_mouse(
        &mut self,
        cx: i32,
        cy: i32,
        left_click: bool,
        right_click: bool,
        wheel_delta: i32,
    ) {
        if !self.is_open || !self.cfg.mouse_support {
            return;
        }
        if wheel_delta > 0 {
            self.nav_up(false);
        } else if wheel_delta < 0 {
            self.nav_down(false);
        }
        if right_click {
            self.nav_back(false);
            return;
        }

        let items = self.build_items();
        let total = items.len();
        if total == 0 {
            return;
        }
        let menu_w = 384i32;
        let menu_x = ((0.06 + self.cfg.menu_pos_x) * 1920.0).round() as i32;
        let list_y = ((0.159 + self.cfg.menu_pos_y) * 1080.0).round() as i32;
        let row_h = 38i32;

        let cur_1 = self.current_op + 1;
        let start_idx = if total <= MENU_MAXOP || cur_1 < MENU_SCROLLOP {
            0
        } else if cur_1 > total.saturating_sub(MENU_BETOP) {
            total.saturating_sub(MENU_MAXOP)
        } else {
            cur_1 - MENU_SCROLLOP
        };
        let end_idx = (start_idx + MENU_MAXOP).min(total);
        let vis_count = (end_idx - start_idx) as i32;

        if cx < menu_x || cx >= menu_x + menu_w || cy < list_y || cy >= list_y + vis_count * row_h {
            return;
        }
        let vis_i = ((cy - list_y) / row_h) as usize;
        let idx = start_idx + vis_i;
        if idx >= total || items[idx].is_break {
            return;
        }
        if self.current_op != idx {
            self.current_op = idx;
            sound::play(MenuSound::NavUpDown);
            self.dirty = true;
        }
        if left_click {
            if matches!(items[idx].right, ItemRight::Slider { adjustable: true, .. }) {
                let dir = if cx < menu_x + menu_w - 75 { -1 } else { 1 };
                self.nav_left_right(dir, false);
            } else {
                self.nav_select(false);
            }
        }
    }

    pub fn push_toast(
        &mut self,
        sender: &str,
        subtitle: &str,
        body: &str,
        duration: Duration,
        play_chime: bool,
    ) {
        if !self.cfg.show_notifications {
            return;
        }
        if self.toasts.len() >= 3 {
            self.toasts.remove(0);
        }
        self.toasts.push(FeedToast {
            sender: sender.to_owned(),
            subtitle: subtitle.to_owned(),
            body: body.to_owned(),
            created_at: Instant::now(),
            duration,
        });
        if play_chime {
            sound::play(MenuSound::TextArrive);
        }
        BRIDGE.overlay_active.store(true, Ordering::Release);
        self.dirty = true;
    }

    pub fn has_visible_hud(&self) -> bool {
        self.is_open
            || self.spooner_mode
            || self.text_prompt.is_some()
            || !self.toasts.is_empty()
            || self.cfg.display_fps
            || self.cfg.display_telemetry
            || self.cfg.display_clock
            || self.cfg.display_analogue_clock
            || self.cfg.display_speedo
            || self.cfg.display_compass
            || self.cfg.display_xyzh
            || self.cfg.cinematic_bars
            || self.cfg.uptime_badge
            || self.cfg.crosshair_style != 0
    }

    /// Periodic animation tick (rainbow fader, toast expiration, world poll, speedo/heading, auto-save).
    pub fn tick_animations(&mut self, now: Instant) {
        crate::native_fitness::poll_timeout();
        // Read-only, low-priority protagonist tracking; no work when these menus are closed.
        if self.is_open
            && matches!(self.current_sub, SubmenuId::SurvivalCores | SubmenuId::FitnessStats | SubmenuId::StaminaModifiers | SubmenuId::CashEditor)
            && hook::is_installed()
            && now.saturating_duration_since(self.last_fitness_poll) >= Duration::from_secs(2)
        {
            self.last_fitness_poll = now;
            if crate::native_fitness::enabled(&self.rvas) {
                let _ = hook::enqueue(MainThreadCmd::FitnessNative(crate::native_fitness::FitnessAction::AutoProbe {
                    attributes: self.current_sub == SubmenuId::FitnessStats,
                }));
            }
            if self.current_sub == SubmenuId::CashEditor {
                let _ = hook::enqueue(MainThreadCmd::RefreshCashBalancesQuiet);
            }
            self.dirty = true;
        }
        let before = self.toasts.len();
        self.toasts.retain(|t| t.alpha(now) > 0.005);
        if self.toasts.len() != before || !self.toasts.is_empty() {
            self.dirty = true;
        }

        if let Some(notice) = hook::take_trainer_notice() {
            if !notice.success {
                sound::play(MenuSound::Error);
            }
            self.push_toast(notice.feature, if notice.success { "Status" } else { "Failed" },
                notice.message, Duration::from_secs(5), notice.success);
        }
        if let Some(result) = hook::take_waypoint_teleport_result() {
            match result {
                Ok((target, is_map)) => {
                    self.custom_coords = target;
                    if self.geofence_alert_mode {
                        sound::play(MenuSound::Error);
                        self.push_toast("Metro DOC", "BEEP BEEP", "Geo-fence alert! (Waypoint position verified.)", Duration::from_secs(4), false);
                    } else {
                        let src = if is_map { "Map Waypoint" } else { "GPS Objective" };
                        self.push_toast(
                            "Menyoo Teleport", src,
                            &format!("Position verified at {:.0}, {:.0}, {:.0}.", target[0], target[1], target[2]),
                            Duration::from_secs(4), true,
                        );
                    }
                }
                Err(reason) => {
                    sound::play(MenuSound::Error);
                    self.push_toast("Menyoo Teleport", "Waypoint Failed", reason, Duration::from_secs(5), false);
                }
            }
        }

        if let Some(result) = hook::take_forward_teleport_result() {
            match result {
                Ok(actual) => {
                    if self.geofence_alert_mode {
                        sound::play(MenuSound::Error);
                        self.push_toast("Metro DOC", "BEEP BEEP", "Geo-fence alert! (Forward position verified.)", Duration::from_secs(4), false);
                    } else {
                        self.push_toast("Menyoo Teleport", "Forward Verified",
                            &format!("Position verified at {:.1}, {:.1}, {:.1}.", actual[0], actual[1], actual[2]),
                            Duration::from_secs(3), true);
                    }
                }
                Err(reason) => {
                    sound::play(MenuSound::Error);
                    self.push_toast("Menyoo Teleport", "Forward Failed", reason, Duration::from_secs(5), false);
                }
            }
        }

        // Poll read-only live world telemetry (~8 Hz when speedo/compass/xyzh active, ~4 Hz otherwise).
        let need_world = self.is_open
            || self.cfg.display_telemetry
            || self.cfg.display_speedo
            || self.cfg.display_compass
            || self.cfg.display_xyzh
            || self.cfg.display_clock
            || self.cfg.display_analogue_clock;
        let poll_ms = if self.cfg.display_speedo || self.cfg.display_compass || self.cfg.display_xyzh {
            120
        } else {
            250
        };
        if need_world && now.duration_since(self.last_world_poll) >= Duration::from_millis(poll_ms) {
            self.last_world_poll = now;
            let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
            if base != 0 && self.rvas.loaded {
                let mut w = trainer::poll_world_telemetry(base, &self.rvas);
                if let Some(pos) = w.player_xyz {
                    if let Some((prev, pt)) = self.prev_world_xyz {
                        let dt = now.duration_since(pt).as_secs_f32();
                        if dt > 0.02 && dt < 2.0 {
                            let dx = pos[0] - prev[0];
                            let dy = pos[1] - prev[1];
                            let dist = dx.hypot(dy);
                            if dist < 250.0 {
                                let raw_mps = dist / dt;
                                w.speed_mps = self.world.speed_mps * 0.45 + raw_mps * 0.55;
                                if w.forward_xy.is_none() {
                                    if dist > 0.15 {
                                        w.heading_deg = (dx.atan2(dy).to_degrees()).rem_euclid(360.0);
                                    } else {
                                        w.heading_deg = self.world.heading_deg;
                                    }
                                }
                            } else {
                                w.speed_mps = 0.0;
                                if w.forward_xy.is_none() {
                                    w.heading_deg = self.world.heading_deg;
                                }
                            }
                        } else {
                            w.speed_mps = self.world.speed_mps;
                            if w.forward_xy.is_none() {
                                w.heading_deg = self.world.heading_deg;
                            }
                        }
                    }
                    self.prev_world_xyz = Some((pos, now));
                }
                if let Some((h, m, _)) = w.clock_hms
                    && !self.time_sync_system
                {
                    self.time_hour = h;
                    self.time_minute = m;
                }
                self.time_paused = w.clock_paused;
                self.world = w;
                let hook_ready = hook::is_installed() && hook::tick_count() >= 15;
                let allow_initial_scan = !hook::auto_install_env() || hook_ready;
                if w.ped_ptr != 0
                    && ((allow_initial_scan && !self.live_vehicles_scanned)
                        || (hook_ready && !self.live_vehicles_named))
                {
                    self.live_vehicles_named = hook_ready;
                    self.rescan_live_vehicles(true);
                }
                if w.ped_ptr != 0 && allow_initial_scan && !self.live_props_scanned {
                    self.rescan_live_props(true);
                }
                if w.ped_ptr != 0 && allow_initial_scan && !self.live_peds_scanned {
                    self.rescan_live_peds(true);
                }
                if !self.live_weathers_scanned {
                    self.rescan_live_weathers(true);
                }
                if w.ped_ptr != 0
                    && ((allow_initial_scan && !self.live_weapons_scanned)
                        || (hook_ready && !self.live_weapons_named))
                {
                    self.live_weapons_named = hook_ready;
                    self.rescan_live_weapons(true, false);
                }
                if w.ped_ptr != 0 && hook_ready && !self.live_attachments_scanned {
                    self.rescan_live_attachments(true);
                }
                let swap_seq = hook::player_skin_swap_seq();
                if swap_seq != self.seen_skin_swap_seq && w.ped_ptr != 0 && hook_ready {
                    self.seen_skin_swap_seq = swap_seq;
                    let model = hook::last_confirmed_skin_hash64();
                    self.active_skin_label = if hook::orig_player_skin_hash64() == 0 {
                        "Original Story Character".into()
                    } else {
                        self.live_peds.iter().find(|p| p.hash64 == model)
                            .map(|p| p.name.clone()).unwrap_or_else(|| format!("0x{model:016X}"))
                    };
                    self.active_outfit_idx = 0;
                    self.live_outfits_scanned = false;
                }
                if w.ped_ptr != 0 && hook_ready && !self.live_outfits_scanned {
                    self.rescan_live_outfits(true);
                }
                self.dirty = true;
            }
        }

        // Periodic live Sync With System Time (every 5 seconds while enabled!)
        if self.time_sync_system && now.duration_since(self.last_clock_sync) >= Duration::from_secs(5) {
            self.last_clock_sync = now;
            let (h, m, s) = local_hms();
            self.time_hour = h;
            self.time_minute = m;
            self.push_live_clock_time(h, m, s);
        }

        if self.cfg.display_analogue_clock
            || self.cfg.display_speedo
            || self.cfg.display_compass
            || self.cfg.display_xyzh
            || self.spooner_mode
            || self.text_prompt.is_some()
        {
            self.dirty = true;
        }

        BRIDGE
            .overlay_active
            .store(self.has_visible_hud(), Ordering::Release);

        // Authentic Menyoo 20 ms Rainbow Fader (`TickRainbowFader` in Routine.cpp).
        if self.cfg.rainbow_mode
            && self.is_open
            && now.duration_since(self.last_rainbow_tick) >= Duration::from_millis(20)
        {
            self.last_rainbow_tick = now;
            self.rainbow_hue = (self.rainbow_hue + 1.8) % 360.0;
            let (r, g, b) = hsv_to_rgb(self.rainbow_hue, 0.92, 1.0);
            self.cfg.titlebox.r = r;
            self.cfg.titlebox.g = g;
            self.cfg.titlebox.b = b;
            self.dirty = true;
        }

        // Glare sweep animation while open + globe enabled (~25 Hz refresh).
        if self.is_open && self.cfg.titlebox_globe {
            self.dirty = true;
        }
        // Live FPS/Telemetry/Clock HUD updates.
        if self.cfg.display_fps || self.cfg.display_telemetry || self.cfg.display_clock {
            self.dirty = true;
        }
        // Periodic config sync every 30s (matching `TickMenyooConfig` in Routine.cpp).
        if self.cfg.sync_with_config
            && now.duration_since(self.last_auto_save) >= Duration::from_secs(30)
        {
            self.last_auto_save = now;
            let _ = self.cfg.save(&self.stuff_dir);
        }
    }

    pub fn toggle_open(&mut self, via_controller: bool) {
        self.using_controller = via_controller;
        if self.is_open {
            self.close_menu();
        } else {
            self.open_menu();
        }
    }

    pub fn open_menu(&mut self) {
        self.is_open = true;
        self.current_sub = self.looc_sub;
        if self.current_sub == SubmenuId::MainMenu {
            self.current_op = 0;
        }
        self.clamp_selection(true);
        sound::play(MenuSound::FocusIn);
        if !self.first_open_done {
            self.first_open_done = true;
            // Exact MAFINS Routine.cpp line 94 homage with a cheeky Sandbox Engine PC joke!
            self.push_toast(
                "",
                "",
                "Menyoo DX12 Overlay — Pure-Rust DirectX 12 Mod Menu",
                Duration::from_secs(7),
                true,
            );
        }
        self.sync_bridge();
        self.dirty = true;
    }

    pub fn close_menu(&mut self) {
        self.looc_sub = self.current_sub;
        self.is_open = false;
        sound::play(MenuSound::Back);
        self.sync_bridge();
        self.dirty = true;
    }

    pub fn nav_up(&mut self, via_controller: bool) {
        self.using_controller = via_controller;
        let items = self.build_items();
        if items.is_empty() {
            return;
        }
        let n = items.len();
        for _ in 0..n {
            if self.current_op == 0 {
                self.current_op = n - 1;
            } else {
                self.current_op -= 1;
            }
            if !items[self.current_op].is_break {
                break;
            }
        }
        sound::play(MenuSound::NavUpDown);
        self.dirty = true;
    }

    pub fn nav_down(&mut self, via_controller: bool) {
        self.using_controller = via_controller;
        let items = self.build_items();
        if items.is_empty() {
            return;
        }
        let n = items.len();
        for _ in 0..n {
            self.current_op = (self.current_op + 1) % n;
            if !items[self.current_op].is_break {
                break;
            }
        }
        sound::play(MenuSound::NavUpDown);
        self.dirty = true;
    }

    pub fn nav_back(&mut self, via_controller: bool) {
        self.using_controller = via_controller;
        if let Some((prev_sub, prev_op)) = self.stack.pop() {
            self.current_sub = prev_sub;
            self.current_op = prev_op;
            self.clamp_selection(true);
            sound::play(MenuSound::Back);
            self.dirty = true;
        } else {
            self.close_menu();
        }
    }

    pub fn nav_select(&mut self, via_controller: bool) {
        self.using_controller = via_controller;
        let items = self.build_items();
        let Some(item) = items.get(self.current_op) else {
            return;
        };
        if item.is_break {
            return;
        }
        let action = item.action;
        if matches!(action, Action::None) {
            sound::play(MenuSound::Error);
            return;
        }
        if !matches!(action, Action::TestSound(_)) {
            sound::play(MenuSound::Select);
        }
        self.execute(action, 0);
        self.dirty = true;
    }

    pub fn nav_left_right(&mut self, dir: i32, via_controller: bool) {
        self.using_controller = via_controller;
        let items = self.build_items();
        let Some(item) = items.get(self.current_op) else {
            return;
        };
        if !matches!(item.right, ItemRight::Slider { adjustable: true, .. }) {
            return;
        }
        sound::play(MenuSound::NavLeftRight);
        self.execute(item.action, dir);
        self.dirty = true;
    }

    fn enter_sub(&mut self, next: SubmenuId) {
        if self.stack.len() < 100 {
            self.stack.push((self.current_sub, self.current_op));
        }
        self.current_sub = next;
        self.current_op = 0;
        if matches!(next, SubmenuId::SurvivalCores | SubmenuId::FitnessStats | SubmenuId::StaminaModifiers | SubmenuId::CashEditor) {
            self.last_fitness_poll = Instant::now() - Duration::from_secs(2);
        }
        self.clamp_selection(true);
    }

    fn clamp_selection(&mut self, forward: bool) {
        let items = self.build_items();
        if items.is_empty() {
            self.current_op = 0;
            return;
        }
        if self.current_op >= items.len() {
            self.current_op = items.len() - 1;
        }
        if items[self.current_op].is_break {
            let n = items.len();
            for _ in 0..n {
                self.current_op = if forward {
                    (self.current_op + 1) % n
                } else if self.current_op == 0 {
                    n - 1
                } else {
                    self.current_op - 1
                };
                if !items[self.current_op].is_break {
                    break;
                }
            }
        }
    }

    pub fn current_title(&self) -> String {
        match self.current_sub {
            SubmenuId::MainMenu => "MENYOO".into(),
            SubmenuId::Players => "Players".into(),
            SubmenuId::PlayerOptions => "Player Options".into(),
            SubmenuId::SurvivalCores => "Survival & Cores".into(),
            SubmenuId::FitnessStats => "Fitness & Attributes".into(),
            SubmenuId::StaminaModifiers => "Stamina Modifiers".into(),
            SubmenuId::CashEditor => "Cash & Bank".into(),
            SubmenuId::WardrobeOutfits => "Wardrobe & Outfits".into(),
            SubmenuId::PlayerModelChanger => "Skin / Model Changer".into(),
            SubmenuId::PlayerBodyPhysique => "Body, Fat & Muscle".into(),
            SubmenuId::PlayerAnimations => "Animations & Stances".into(),
            SubmenuId::PlayerProofs => "Damage Proofs".into(),
            SubmenuId::PedSpawner => "Peds, Squad & AI".into(),
            SubmenuId::PlayerControls => "First-Person & Camera".into(),
            SubmenuId::VehicleOptions => "Vehicle Options".into(),
            SubmenuId::VehicleTechSystems => "Vehicle Tech Systems".into(),
            SubmenuId::VehicleSpawner => "Vehicle Spawner".into(),
            SubmenuId::VehicleCustoms => "Menyoo Customs".into(),
            SubmenuId::VehicleExtras => "Extras (1-13) & Neon".into(),
            SubmenuId::VehicleDoors => "Vehicle Doors".into(),
            SubmenuId::SavedVehicles => "Saved Vehicles".into(),
            SubmenuId::TeleportOptions => "Locations".into(),
            SubmenuId::TeleportMetro => "Metro Landmarks".into(),
            SubmenuId::TeleportCustomCoords => "Custom Coordinates".into(),
            SubmenuId::TeleportFavourites => "Favourites".into(),
            SubmenuId::WeaponOptions => "Weapon Options".into(),
            SubmenuId::WeaponAttachments => "Weapon Attachments".into(),
            SubmenuId::WeatherLighting => "Weather Options".into(),
            SubmenuId::WeatherTint => "Ambient Tint RGB".into(),
            SubmenuId::TimeOptions => "Time Options".into(),
            SubmenuId::ObjectSpooner => "Object Spooner".into(),
            SubmenuId::SpoonerDatabase => "Spooner Entity DB".into(),
            SubmenuId::SpoonerSettings => "Spooner Settings".into(),
            SubmenuId::SpoonerScenes => "Saved Spooner Scenes".into(),
            SubmenuId::MiscOptions => "Misc Options".into(),
            SubmenuId::StudioPresets => "Studio Presets".into(),
            SubmenuId::VisionHax => "Vision Hax".into(),
            SubmenuId::HudOptions => "HUD Options".into(),
            SubmenuId::EngineTools => "Host Tools".into(),
            SubmenuId::MemoryScanner => "Memory Scanner".into(),
            SubmenuId::RvaInspector => "RVA Inspector".into(),
            SubmenuId::Settings => "Settings".into(),
            SubmenuId::SettingsThemes => "Themes".into(),
            SubmenuId::SettingsColours => "Menu Colours".into(),
            SubmenuId::SettingsColourEdit(t) => format!("Set {}", t.title()),
            SubmenuId::SettingsFonts => "Menu Fonts".into(),
            SubmenuId::SettingsFontEdit(t) => t.title().into(),
            SubmenuId::SettingsMenuPos => "Menu Position".into(),
            SubmenuId::SettingsSound => "Sound Settings".into(),
            SubmenuId::SettingsFreeCamBinds => "FreeCam Keybinds".into(),
        }
    }

    /// Builds the full item list for the active submenu (1:1 MAFINS MenyooSP structure!).
    pub fn build_items(&self) -> Vec<MenuItem> {
        let mut items = Vec::with_capacity(24);
        let proxy = crate::is_proxy_mode();
        let has_trainer = !proxy || hook::is_installed();
        match self.current_sub {
            // Exact 1:1 original `MainMenu.cpp` order when game trainer hooks are active;
            // clean zero-dead-button Universal DX12 menu on any other DX12 game!
            SubmenuId::MainMenu => {
                if has_trainer {
                    items.push(MenuItem::submenu("Players", SubmenuId::Players, "Active session & hardware status", true));
                    items.push(MenuItem::submenu("Player Options", SubmenuId::PlayerOptions, "God Mode, Invisibility, Seatbelt, Ignored, Wanted, No-Clip & Super Run", true));
                    items.push(MenuItem::submenu("Vehicle Options", SubmenuId::VehicleOptions, "All-Vehicles Spawner, Rainbow/RGB Customs, Seatbelt, Horn Boost & Fly", true));
                    items.push(MenuItem::submenu("Teleport Options", SubmenuId::TeleportOptions, "Waypoint Teleport, landmarks, custom XYZ & favourites", true));
                    items.push(MenuItem::submenu("Weapon Options", SubmenuId::WeaponOptions, "Balanced Loadout, Weapon Browser, Infinite Ammo, No Reload & Explosive", true));
                    items.push(MenuItem::submenu("Weather Options", SubmenuId::WeatherLighting, if proxy { "Live world weather presets" } else { "Engine weather, real-time ambient GI & SSAO" }, true));
                    items.push(MenuItem::submenu("Time Options", SubmenuId::TimeOptions, if proxy { "Live world clock, sunrise/sunset presets & clock HUD" } else { "World clock, Game speed, bullet time & clock HUD" }, true));
                    items.push(MenuItem::submenu("Object Spooner", SubmenuId::ObjectSpooner, "LIVE world prop spawner, move/rotate/freeze/god-mode & deletion", true));
                    items.push(MenuItem::submenu("Misc Options", SubmenuId::MiscOptions, "Meteor Shower, Studio Presets, Vision Hax, Population Density & Tools", true));
                    items.push(MenuItem::submenu("Settings", SubmenuId::Settings, "Themes, colours, fonts, sounds & INI config", true));
                } else {
                    items.push(MenuItem::submenu("Vision Hax (GPU Shaders)", SubmenuId::VisionHax, "16 live DirectX 12 HLSL screen filters + Exposure, Contrast & Saturation", true));
                    items.push(MenuItem::submenu("HUD & Crosshair Options", SubmenuId::HudOptions, "Live FPS, VRAM/RAM Telemetry Bar, Clocks, Letterbox & Crosshairs", true));
                    items.push(MenuItem::submenu("Live Memory Scanner", SubmenuId::MemoryScanner, "Scan & edit Float32/Int32 values live in any DX12 game's RAM", true));
                    items.push(MenuItem::submenu("DX12 Tools & Frame Cap", SubmenuId::EngineTools, "Universal FPS Cap, PNG Screenshot, Hot-Reload & Live GPU/RAM Stats", true));
                    items.push(MenuItem::submenu("Settings & Themes", SubmenuId::Settings, "16 Themes, custom colours, fonts, position, sounds & INI config", true));
                    items.push(MenuItem::submenu("Session & Game Info", SubmenuId::Players, "Active DirectX 12 overlay status, input mode & optional rvas.json", true));
                }
            }

            SubmenuId::Players => {
                let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
                let pad = BRIDGE.pad_connected.load(Ordering::Relaxed);
                let mode_str = if !proxy {
                    "Integrated Host"
                } else if has_trainer {
                    "DX12 Proxy + Live Trainer"
                } else {
                    "Universal DX12 Overlay"
                };
                items.push(MenuItem::tag("Overlay Mode", mode_str.into(), "Active Menyoo DX12 attachment mode", true));
                items.push(MenuItem::tag("Input Mode", if pad { "Gamepad Pad + KB/M" } else { "PC Keyboard & Mouse" }.into(), "Detected active input controller", true));
                items.push(MenuItem::tag("Process Image Base", if base != 0 { format!("0x{base:X}") } else { "Preview Mode".into() }, "Mapped virtual base address for scanner / hooks", true));
                items.push(MenuItem::tag("Presented Frames", format!("{}", BRIDGE.frame_count.load(Ordering::Relaxed)), "Live frames presented through DX12 swapchain", true));
                if has_trainer {
                    items.push(MenuItem::sep("---Live World (rvas.json)---"));
                    let xyz_str = self.world.player_xyz.map_or_else(
                        || if base == 0 { "Preview Mode".into() } else { "Waiting for ped".into() },
                        |[x, y, z]| format!("{x:.1}, {y:.1}, {z:.1}"),
                    );
                    items.push(MenuItem::tag("Player XYZ", xyz_str, "Live CPed position read via hot-reloadable rvas.json", true));
                    let clk_str = self.world.clock_hms.map_or_else(
                        || format!("{:02}:{:02} (Preview)", self.time_hour, self.time_minute),
                        |(h, m, s)| format!("{h:02}:{m:02}:{s:02}{}", if self.world.clock_paused { " [PAUSED]" } else { "" }),
                    );
                    items.push(MenuItem::tag("World Clock", clk_str, "Live g_Clock world time read from RAM", true));
                    items.push(MenuItem::tag("World Pools", format!("Peds {}/{}  Vehs {}/{}", self.world.peds_active, self.world.peds_max, self.world.vehs_active, self.world.vehs_max), "Active ped & vehicle pool occupancy", true));
                }
                items.push(MenuItem::tag("RVA Trainer Map", if has_trainer && self.rvas.loaded { format!("{} RVAs (Ctrl+F7)", self.rvas.populated_count()) } else { "None (Universal Mode)".into() }, "Drop a matching menyooStuff/rvas.json to unlock game trainer tabs", true));
                items.push(MenuItem::tag("Menyoo Version", "v2.0 Universal DX12".into(), "Pure-Rust DirectX 12 Overlay, Vision Hax & Trainer", true));
            }

            SubmenuId::PlayerOptions => {
                items.push(MenuItem::submenu("Skin / Model Changer", SubmenuId::PlayerModelChanger, "Play as ANY live ped skin/model from the game catalog + change their outfits!", true));
                items.push(MenuItem::submenu("Body, Fat & Muscle", SubmenuId::PlayerBodyPhysique, "Live Body Fat, Muscle / Brawniness, Body Scale/Height & Physique Presets!", true));
                items.push(MenuItem::submenu("Wardrobe & Saved Outfits", SubmenuId::WardrobeOutfits, "Apply outfits by Numeric ID / Hash, browse all live MetaPed outfits & save presets!", true));
                items.push(MenuItem::submenu("Survival & Cores", SubmenuId::SurvivalCores, "Survival Cores, Metabolism, Special Ability, Heat Shield, Witnesses & Flags!", true));
                items.push(MenuItem::submenu("Cash / Wallet & Bank", SubmenuId::CashEditor, "Read Story Mode balances and grant cash via game-owned transactions", true));
                items.push(MenuItem::submenu("Animations, Stances & Carry", SubmenuId::PlayerAnimations, "World Scenarios, Hands Up, Guard, Crouch, Prone, Restrain & Body Carry!", true));
                items.push(MenuItem::submenu("First-Person & Camera", SubmenuId::PlayerControls, "True First-Person Mode (On-Foot & Vehicle POV), Photo/Drone FreeCam & Live FOV!", true));
                items.push(MenuItem::submenu("Damage Proofs", SubmenuId::PlayerProofs, "Toggle individual Bullet, Fire, Collision, Melee, Explosion & Projectile proofs", true));
                items.push(MenuItem::submenu("Peds, Pets & Bodyguards", SubmenuId::PedSpawner, "Armed Defenders/Attackers, Pet Companion, Animal Riding & Train Warp!", true));
                items.push(MenuItem::sep("---Main-Thread Cheats---"));
                items.push(MenuItem::option("Replenish Player & Vehicle (Cheat)", Action::ReplenishPlayer, "Calls built-in Cheat #2 (Health + Armor + Stamina + Vehicle Repair)", true));
                items.push(MenuItem::toggle("Invincibility (God Mode)", self.player_invincible, Action::TogglePlayerInvincible, "True native DPF_NotDamagedByAnything + health & armor replenish", true));
                items.push(MenuItem::toggle("Never Wanted", self.player_never_wanted, Action::ToggleNeverWanted, "Clears & locks Metro PD wanted level at 0 stars", true));
                items.push(MenuItem::slider("Wanted Level (6-Star Scale)", format!("{} / 6", self.player_wanted_level), Action::AdjustWantedLevel, "True 6-Star Metro Wanted Scale (0 - 6, uncapped max_wanted_level)!", true));
                items.push(MenuItem::option("Wipe All Crime Heat & ID", Action::WipeAllCrimeHeat, "Clears wanted stars, vehicle plate heat, hot-area timer & bounty!", true));
                items.push(MenuItem::toggle("First-Person Mode", self.first_person_mode, Action::ToggleFirstPerson, "True First-Person POV on foot & inside vehicles (tune height/FOV in First-Person & Camera!)", true));
                items.push(MenuItem::toggle("Photo / Drone Cam (Detached)", self.detached_cam_mode, Action::ToggleDetachedCam, "Detaches ONLY the camera to fly freely while your character stays posed!", true));
                items.push(MenuItem::toggle("FreeCam (No-Clip Flight)", self.freecam_enabled, Action::ToggleFreeCam, "3D camera-aligned flight (customize binds in FreeCam Keybinds!)", true));
                items.push(MenuItem::slider("No-Clip Flight Speed", format!("{:.2}x", self.noclip_speed), Action::AdjustNoclipSpeed, "Adjust FreeCam/No-Clip flight speed (0.25x - 5.00x)", true));
                items.push(MenuItem::submenu("FreeCam Keybinds", SubmenuId::SettingsFreeCamBinds, "Customize Forward/Back/Left/Right/Up/Down/Turbo/Toggle keys & AZERTY presets", true));
                items.push(MenuItem::sep("---Superpowers & Scale (LIVE)---"));
                items.push(MenuItem::option("Orbital Strike At Crosshair", Action::OrbitalStrikeAtCrosshair, "Drops a 5-stage sky-to-ground orbital beam directly on your crosshair target!", true));
                items.push(MenuItem::option("Hulk Ground Slam Now", Action::HulkGroundSlamNow, "Blasts a 44m radial shockwave + perimeter impact ring launching cars & NPCs skyward!", true));
                items.push(MenuItem::toggle("Hulk Slam Hotkey (Space+E / LB+X)", self.hulk_slam_loop, Action::ToggleHulkSlamLoop, "Press Space+E or LB+X on foot anytime to unleash a Hulk Ground Slam!", true));
                items.push(MenuItem::toggle("Grapple / Web Pull (Hold G / LB+RB)", self.grapple_pull_mode, Action::ToggleGrapplePull, "Hold G or LB+RB to zip/swing rapidly along your crosshair vector!", true));
                items.push(MenuItem::toggle("Breathe Fire (Hold F / RB)", self.player_breathe_fire, Action::ToggleBreatheFire, "Classic Menyoo dragon breath: hold F or Gamepad RB on foot to breathe flame streams!", true));
                items.push(MenuItem::toggle("Ghost Rider Mode", self.player_ghost_rider, Action::ToggleGhostRider, "Flaming player aura & blazing rear wheel trail when driving!", true));
                items.push(MenuItem::toggle("Player Forcefield Aura", self.player_forcefield, Action::TogglePlayerForcefield, "Continuously repels nearby NPCs & vehicles radially outward!", true));
                items.push(MenuItem::toggle("PTFX Hand Flame Trails", self.player_hand_flame_ptfx, Action::ToggleHandFlamePtfx, "Twin flame particle trails streaming from both hands!", true));
                items.push(MenuItem::slider("Player Scale (Tiny..Giant)", format!("{:.2}x", self.player_scale), Action::AdjustPlayerScale, "Live CPed 3D basis scale (0.45x Tiny - 2.00x Giant)!", true));
                items.push(MenuItem::slider("Player Opacity (Alpha)", format!("{}", self.player_alpha), Action::AdjustPlayerAlpha, "Live SetEntityAlpha transparency (0 Invisible - 255 Solid)!", true));
                items.push(MenuItem::option("Ignite Self (Flame Burst)", Action::IgniteSelfOrNearby(false), "Spawns a flame burst on local player (God Mode recommended!)", true));
                items.push(MenuItem::option("Ignite Nearby Enemies", Action::IgniteSelfOrNearby(true), "Ignites up to 8 nearby hostile NPCs within 32m!", true));
                items.push(MenuItem::option("Sky-Launch + Parachute (+180m)", Action::SkyLaunchParachute, "Warps +180m into the sky with controlled forward glide impulse!", true));
                items.push(MenuItem::toggle("Parachute Glide Mode", self.player_parachute_glide, Action::ToggleParachuteGlide, "Smooth controlled aerodynamic glide whenever airborne above 20m!", true));
                items.push(MenuItem::toggle("Scuba / Deep Dive Mode", self.player_scuba_dive, Action::ToggleScubaDive, "Unlimited underwater breath + W underwater jet propulsion!", true));
                items.push(MenuItem::sep("---Abilities, Wardrobe & Physics---"));
                items.push(MenuItem::toggle("Super Run (Shift+W / LS+A)", self.player_super_run, Action::ToggleSuperRun, "Hold W+Shift or Left Stick + A on foot for superhuman Metro sprint boost", true));
                items.push(MenuItem::toggle("Super Jump", self.player_super_jump, Action::ToggleSuperJump, "Sets native PLAYER_RESET_FLAG_SUPER_JUMP_ON every frame", true));
                items.push(MenuItem::toggle("No Ragdoll", self.player_no_ragdoll, Action::ToggleNoRagdoll, "Disables ped ragdoll flag bit on CPed component", true));
                items.push(MenuItem::toggle("Invisibility", self.player_invisible, Action::TogglePlayerInvisible, "Shares visibility ownership with First-Person; releases the recorded player on target change.", true));
                items.push(MenuItem::tag("Visibility State", hook::visibility_status(), "Tracks issued alpha calls, not verified rendering.", true));
                items.push(MenuItem::toggle("Seatbelt", self.player_seatbelt, Action::ToggleSeatbelt, "LIVE CPedScriptConfigFlags + in-vehicle anti-eject / anti-ragdoll!", true));
                items.push(MenuItem::toggle("Ignored By Everyone", self.player_ignored, Action::ToggleIgnored, "LIVE SetPoliceIgnorePlayer + SetEveryoneIgnorePlayer + ped AI flags!", true));
                items.push(MenuItem::toggle("Auto-Clean", self.player_auto_clean, Action::ToggleAutoClean, "Continuously cleans dirt and damage decals", true));
                items.push(MenuItem::option("Randomize Wardrobe", Action::RandomizeWardrobe, "LIVE native SetPedRandomVariation on local player ped!", true));
                items.push(MenuItem::option("Skyfall Launch (+26 m/s)", Action::ForcePlayerSkyfall, "Unfreezes & launches player skyward for instant skydiving!", true));
                items.push(MenuItem::option("Clone Player (Defender Twin)", Action::ClonePlayerPed(1), "Spawns an armed invincible twin of your player ped who fights for you!", true));
                items.push(MenuItem::option("Clone Player (Evil Attacker)", Action::ClonePlayerPed(2), "Spawns an armed hostile clone of your player ped who attacks you!", true));
                items.push(MenuItem::option("Force Ragdoll / Trip", Action::ForcePlayerRagdoll, "Unfreezes & triggers a brief ragdoll tumble on local player ped!", true));
                items.push(MenuItem::option("Use Nearest World Scenario", Action::UseNearestScenario, "Native TASK_USE_NEAREST_SCENARIO_TO_POS (sit on bench, lean, ATM, prop)!", true));
                items.push(MenuItem::toggle("Drunk Mode (Stagger Sway)", self.player_drunk_mode, Action::ToggleDrunkMode, "Classic Menyoo staggered walking weave while on foot!", true));
                items.push(MenuItem::toggle("Super Swim + Inf Breath", self.player_super_swim, Action::ToggleSuperSwim, "Hold Shift + W in water for turbo torpedo swim & zero drowning!", true));
                items.push(MenuItem::option("Clear Player Tasks (Unstick)", Action::ClearPlayerTasks, "Immediately clears all active AI/animation tasks on local player ped!", true));
            }

            SubmenuId::SurvivalCores => {
                use crate::native_fitness::{self as nf, FitnessAction as F};
                let d = hook::live_diag_snapshot();
                let available = hook::survival_refill_available(&self.rvas);
                let native_enabled = nf::enabled(&self.rvas);
                let native_active = native_enabled && hook::is_installed();
                items.push(MenuItem::tag("Active Character", nf::active_character().filter(|_| native_active).map(nf::character_name).unwrap_or("Not detected").into(), "Automatically follows the current Story Mode character", true));
                items.push(MenuItem::submenu("Fitness & Attributes", SubmenuId::FitnessStats, "Bar capacities and read-only Fitness level stats for the active character", true));
                items.push(MenuItem::sep("---Resource Refills---"));
                items.push(MenuItem::option("Refill All Survival Bars", Action::ReplenishAllCores,
                    if native_enabled { "Native Health/Stamina/Armor/Focus + separate engine cores/metabolism; see both results" } else { "Request all mapped engine refills; does not increase permanent attributes" },
                    hook::is_installed() && (native_enabled || available != 0)));
                for (flag, name, desc, native) in [
                    (hook::REFILL_HEALTH, "Refill Health", "Restore health", Some(F::RefillHealth)),
                    (hook::REFILL_ARMOR, "Refill Body Armor / Vest", "Restore equipped armor; does not spawn a vest", Some(F::SetArmor)),
                    (hook::REFILL_STAMINA, "Refill Stamina", "Restore stamina only", Some(F::RefillStamina)),
                    (hook::REFILL_FOCUS, "Refill Focus", "Restore enabled special ability meters", Some(F::RefillFocus)),
                    (hook::REFILL_CORES, "Refill Survival Cores", "Survival core component", None),
                    (hook::REFILL_SPECIAL_CORES, "Refill Special Cores", "Separate dual special cores helper", None),
                    (hook::REFILL_METABOLISM, "Reset Metabolism / Fatigue", "Existing conditional metabolism timer reset", None),
                ] {
                    if native_enabled && let Some(action) = native {
                        items.push(MenuItem::option(name, Action::FitnessNative(action), desc, native_active));
                    } else {
                        items.push(MenuItem::option(name, Action::RefillSurvival(flag), desc, available & flag != 0));
                    }
                }
                items.push(MenuItem::sep(if native_enabled { "---Infinite Resources (Native + Engine)---" } else { "---Infinite Resources (Engine)---" }));
                items.push(MenuItem::toggle("Infinite Body Armor", self.player_inf_armor, Action::ToggleInfArmor,
                    if native_enabled { "Refill equipped armor parts on idle script ticks" } else { "Repeat engine armor refill without God Mode" },
                    self.player_inf_armor || native_active || available & hook::REFILL_ARMOR != 0));
                items.push(MenuItem::toggle("Infinite Stamina", self.player_inf_stamina, Action::ToggleInfStamina,
                    "Periodic refill; native stamina modifiers take priority when active",
                    self.player_inf_stamina || native_active || available & hook::REFILL_STAMINA != 0));
                items.push(MenuItem::submenu("Stamina Modifiers (Native)", SubmenuId::StaminaModifiers, "Adjust depletion/recharge without constantly refilling stamina", true));
                items.push(MenuItem::toggle("Infinite Focus / Eagle Eye", self.player_eagle_eye, Action::ToggleEagleEye,
                    if native_enabled { "Refill enabled Focus slots on idle script ticks; does not unlock abilities" } else { "Periodic legacy engine Focus refill" },
                    self.player_eagle_eye || native_active || available & hook::REFILL_FOCUS != 0));
                items.push(MenuItem::toggle("Infinite Cores & Special", self.player_inf_cores_special, Action::ToggleInfCoresSpecial,
                    "Periodically refill all available bars and mapped engine cores", self.player_inf_cores_special || native_active || available != 0));
                if native_enabled {
                    items.push(MenuItem::tag("Native Auto Refill", nf::periodic_refill_status(), "Verified/requested mask: health 01, armor 02, stamina 04, focus 20. Explicit jobs take priority.", true));
                }
                items.push(MenuItem::sep("---Temporary Buffs---"));
                items.push(MenuItem::option("Apply All Buffs", Action::FitnessNative(F::AllBuffs { on: true }), "One script request: Health, Stamina and Focus", native_active));
                items.push(MenuItem::option("Remove All Buffs", Action::FitnessNative(F::AllBuffs { on: false }), "May remove naturally acquired boosts", native_active));
                for (kind,name) in ["Health / Strength","Stamina / Cardio","Focus"].into_iter().enumerate() {
                    items.push(MenuItem::option(&format!("Apply {name} Buff"), Action::FitnessNative(F::Boost {kind:kind as u8,on:true}), "One-shot boost; verify game buff icon", native_active));
                    items.push(MenuItem::option(&format!("Remove {name} Buff"), Action::FitnessNative(F::Boost {kind:kind as u8,on:false}), "May remove a naturally acquired buff", native_active));
                }
                items.push(MenuItem::sep("---Character Maintenance---"));
                items.push(MenuItem::option("Clean Ped Blood & Dirt", Action::CleanPedDamage, "Clears blood splatters, mud & wound decals via native ped_clean_damage!", true));
                items.push(MenuItem::option("Clear Bounty & Regional Heat", Action::ClearBountyAndHeat, "Clears global bounty state, PCF_HasBounty flag & active wanted stars!", true));
                items.push(MenuItem::toggle("CCTV / Surveillance Shield", self.player_cctv_shield, Action::ToggleCctvStealthShield, "Shields player from security cameras, witnesses & crime recognition!", true));
                items.push(MenuItem::toggle("No Open-Carry Civilian Panic", self.player_no_open_carry_panic, Action::ToggleNoOpenCarryPanic, "Clears HasBrandishedWeapon so holding firearms never panics NPCs!", true));
                items.push(MenuItem::sep("---Regional Heat & Combat Flags---"));
                items.push(MenuItem::toggle("Heat Shield (No Witnesses)", self.player_no_witnesses, Action::ToggleNoWitnesses, "Stamps PCF_CantWitnessCrimes (113) on nearby NPCs + auto-intimidate (380)!", true));
                items.push(MenuItem::toggle("One-Shot Enemies (PCF 106)", self.player_one_shot_npcs, Action::ToggleOneShotNpcs, "Stamps PCF_OneShotWillKillPed (106) on nearby hostile & roaming NPCs!", true));
                items.push(MenuItem::toggle("Never Drown / Infinite Breath", self.player_never_drown, Action::ToggleNeverDrown, "Clears PCF_DrownsInWater (211) & PCF_DrownsInSinkingVehicle (213)!", true));
                items.push(MenuItem::toggle("Bulletproof Inside Vehicles", self.player_bulletproof_in_veh, Action::ToggleBulletproofInVeh, "Clears PCF_CanBeShotInVehicle (216) so gunfire cannot hit you while driving!", true));
                items.push(MenuItem::sep("---Sandbox Engine Realism & Ped Flags---"));
                items.push(MenuItem::toggle("Keep Engine On When Exiting", self.player_leave_engine_on, Action::TogglePedConfigFlag(72), "Sets PCF_LeaveEngineOnWhenExitingVehicles (72) for getaway readiness!", true));
                items.push(MenuItem::toggle("Disable Auto-Holster", self.player_no_auto_holster, Action::TogglePedConfigFlag(108), "Sets PCF_DisablePlayerAutoHolster (108) so your weapon stays drawn!", true));
                items.push(MenuItem::toggle("No Melee Knockout", self.player_no_melee_ko, Action::TogglePedConfigFlag(242), "Sets PCF_DisableMeleeKnockout (242) to never get KO'd in brawls!", true));
                items.push(MenuItem::toggle("Never Lose Hat / Props", self.player_keep_props, Action::TogglePedConfigFlag(310), "Clears PCF_CanLosePropsOnDamage (310) so hats & shades stay on!", true));
                items.push(MenuItem::toggle("Force Stealth Stance", self.player_stealth_stance, Action::TogglePedConfigFlag(123), "Sets PCF_RequestStealthMovement (123) for instant crouch-stealth!", true));
                items.push(MenuItem::toggle("Zero-G Floating Ragdoll", self.player_zero_g_ragdoll, Action::TogglePedConfigFlag(477), "Sets PCF_RagdollFloatsIndefinitely (477) for hilarious floating ragdolls!", true));
                items.push(MenuItem::sep("---Focus Diagnostics---"));
                items.push(MenuItem::option("Inspect Focus", Action::FitnessNative(F::ProbeFocus), "Read both documented ability slots and saved attribute 24 without writing", native_active));
                let focus = if native_active { nf::focus_snapshot() } else { None };
                let flag = |value: Option<bool>| match value { Some(true) => "Yes", Some(false) => "No", None => "?" };
                for i in 0..2 {
                    let value = focus.map(|s| {
                        let slot = s.slots[i];
                        let meter = slot.meter.map(|v| format!("{v:.3}")).unwrap_or("N/A".into());
                        format!("{}/{}/{}", flag(slot.enabled), flag(slot.active), meter)
                    }).unwrap_or("Not read".into());
                    items.push(MenuItem::tag(&format!("Focus Slot {i}"), value, "Last probe: enabled / active / raw meter", true));
                }
                items.push(MenuItem::tag("Attribute 24 (Meter Candidate)", focus.and_then(|s| s.saved_meter).map(|v| v.to_string()).unwrap_or("Not read".into()), "Runtime attribute identified in saves; not proof of the live HUD value", true));
                items.push(MenuItem::sep("---Diagnostics---"));
                items.push(MenuItem::tag("Native Backend", if native_active { nf::context_status().into() } else { "Disabled".into() }, "Script-native refills and buffs", true));
                items.push(MenuItem::tag("Last Engine Refill", format!("0x{:02X} / 0x{:02X}", d.refill_issued, d.refill_request), "Issued/requested: health 01, armor 02, stamina 04, cores 08, special cores 10, focus 20, metabolism 40", true));
                items.push(MenuItem::tag("Survival Cores Comp", if d.ped_cores_comp > 0x10000 { format!("0x{:X}", d.ped_cores_comp) } else { "Standby".into() }, "Live Sandbox Engine survival core component pointer", true));
                items.push(MenuItem::tag("Special Ability Comp", if d.ped_special_comp > 0x10000 { format!("0x{:X}", d.ped_special_comp) } else { "Standby".into() }, "Live Sandbox Engine special ability component pointer", true));
            }

            SubmenuId::FitnessStats => {
                use crate::native_fitness::{self as nf, FitnessAction as F};
                let active = nf::enabled(&self.rvas) && hook::is_installed();
                let snap = if active { nf::snapshot() } else { None };
                items.push(MenuItem::tag("Active Character", nf::active_character().filter(|_| active).map(nf::character_name).unwrap_or("Detecting...").into(), "Automatically refreshed while this menu is open; writes resolve the active character again", true));
                items.push(MenuItem::tag("Native Backend", if active { nf::context_status().into() } else { "Disabled".into() }, "Opt-in Scarlett script hook", true));
                items.push(MenuItem::sep("---Fitness Levels (Read Only)---"));
                items.push(MenuItem::option("Read Fitness Levels", Action::FitnessNative(F::ProbeLevels), "Read saved currentlevel stats; live physique can differ", active));
                let levels = if active { nf::level_snapshot() } else { None };
                for (i, name) in nf::LEVEL_NAMES.into_iter().enumerate() {
                    let value = levels.and_then(|s| s.levels[i]).map(|v| format!("{} / {}", v + 1, nf::LEVEL_MAX[i] + 1)).unwrap_or("Not read".into());
                    items.push(MenuItem::tag(name, value, "Saved stat displayed as a one-based level; not verified against the Fitness app", true));
                }
                items.push(MenuItem::sep("---Bar Capacities---"));
                items.push(MenuItem::option("Refresh Capacities", Action::FitnessNative(F::Probe), "Read the current protagonist immediately", active));
                items.push(MenuItem::option("Max All Capacities", Action::FitnessNative(F::Progress {mask:15,max:true}), "Set all four active character bar capacities to 100; permanent change", active));
                for (kind,name) in nf::NAMES.into_iter().enumerate() {
                    let value = snap.map(|s| format!("{} / {}",s.current[kind],s.paired[kind])).unwrap_or("Not read".into());
                    items.push(MenuItem::sep(&format!("---{name}---")));
                    items.push(MenuItem::tag("Rank / Paired Rank", value, "Current and paired capacity ranks (0-100); not the Fitness app level", true));
                    items.push(MenuItem::option(&format!("{name} +10"),Action::FitnessNative(F::Progress {mask:1 << kind,max:false}),"Raise both paired ranks by 10, capped at 100; synchronize persistent statistics",active));
                    items.push(MenuItem::option(&format!("Max {name}"),Action::FitnessNative(F::Progress {mask:1 << kind,max:true}),"Set both paired ranks and save stats to 100",active));
                }
            }

            SubmenuId::StaminaModifiers => {
                use crate::native_fitness::{self as nf, FitnessAction as F};
                let active = nf::enabled(&self.rvas) && hook::is_installed();
                let diag = nf::stamina_diagnostics();
                let selected = self.stamina_multiplier_steps.map(|step| f32::from(step.min(20)) * 0.25);
                let pair = |values: Option<[f32; 2]>| values.map(|[drain, recharge]| format!("{drain:.2}x / {recharge:.2}x")).unwrap_or("Not read".into());
                items.push(MenuItem::tag("Active Character", nf::active_character().filter(|_| active).map(nf::character_name).unwrap_or("Not detected").into(), "Apply resolves the current Story Mode character again", true));
                items.push(MenuItem::slider("Drain Multiplier", format!("{:.2}x", selected[0]), Action::AdjustStaminaMultiplier { recharge: false }, "0-5x in steps of 0.25; zero depletion is experimental", true));
                items.push(MenuItem::slider("Recharge Multiplier", format!("{:.2}x", selected[1]), Action::AdjustStaminaMultiplier { recharge: true }, "0-5x in steps of 0.25; select Apply to write", true));
                items.push(MenuItem::option("Apply Multipliers", Action::FitnessNative(F::ApplyStaminaModifiers { depletion: selected[0], recharge: selected[1] }), "Capture exact originals on first apply; validate native readback", active));
                items.push(MenuItem::option("Restore Original Multipliers", Action::FitnessNative(F::RestoreStaminaModifiers), "Restore captured values on the original ped, not a guessed 1.0", active));
                items.push(MenuItem::option("Read Current Multipliers", Action::FitnessNative(F::ReadStaminaModifiers), "Read-only check of the actual native values", active));
                items.push(MenuItem::sep("---Last Native Result---"));
                items.push(MenuItem::tag("Last Target", diag.character.map(nf::character_name).unwrap_or("Not read").into(), "Character associated with the last multiplier operation", true));
                items.push(MenuItem::tag("Original Drain / Recharge", pair(diag.original), "Captured values retained until restore", true));
                items.push(MenuItem::tag("Applied Drain / Recharge", pair(diag.target), "Last requested override; not constantly reapplied", true));
                items.push(MenuItem::tag("Observed Drain / Recharge", pair(diag.observed), "Most recent successful readback", true));
                items.push(MenuItem::tag("Status", diag.status.into(), diag.status, true));
                if self.player_inf_stamina {
                    items.push(MenuItem::tag("Engine Infinite Stamina", "On".into(), "Turn the legacy refill loop off to test the multiplier effect", true));
                }
            }

            SubmenuId::CashEditor => {
                let d = hook::live_diag_snapshot();
                let fmt_dollars = |dollars: i64| -> String {
                    let sign = if dollars < 0 { "-" } else { "" };
                    let raw = dollars.unsigned_abs().to_string();
                    let mut out = String::with_capacity(raw.len() + raw.len() / 3 + 2);
                    for (i, ch) in raw.chars().rev().enumerate() {
                        if i > 0 && i % 3 == 0 {
                            out.push(',');
                        }
                        out.push(ch);
                    }
                    let formatted: String = out.chars().rev().collect();
                    format!("{sign}${formatted}")
                };
                use crate::native_fitness::{self as nf, FitnessAction as F};
                let hook_active = hook::is_installed();
                let native_active = nf::enabled(&self.rvas) && hook_active;
                let busy = nf::cash_busy();
                let tx = nf::cash_diagnostics();
                items.push(MenuItem::tag("Active Character", nf::active_character().filter(|_| native_active).map(nf::character_name).unwrap_or("Not detected").into(), "Automatically follows the current protagonist", true));
                items.push(MenuItem::sep("---Live Story Mode Balances---"));
                let mask = if hook::is_installed() { d.cash_valid } else { 0 };
                let show = |bit, value| if mask & bit != 0 { fmt_dollars(value) } else { "Unavailable".into() };
                items.push(MenuItem::tag("Pocket Cash", show(1, d.cash_pocket), "Last validated balance query; not an assumed zero", true));
                items.push(MenuItem::tag(if mask & 16 != 0 { "Other Accounts" } else { "Wallet Slot" }, show(2, d.cash_wallet), "Title residual after subtracting pocket, bank and stash; otherwise configured wallet slot", true));
                items.push(MenuItem::tag("Bank", show(4, d.cash_bank), "Read-only bank balance; deposits unavailable", true));
                items.push(MenuItem::tag("Safehouse Stash", show(32, d.cash_stash), "Distinct read-only stash; unavailable in configured-slot fallback", true));
                items.push(MenuItem::tag(
                    if mask & 16 != 0 { "Title Total" } else { "Configured Slot Total" },
                    show(8, d.cash_total),
                    "Exact title total on supported build; otherwise sum of three distinct configured slots",
                    true,
                ));
                items.push(MenuItem::option("Refresh Live Balances", Action::RefreshCashBalances, "Queries CInventory::GetCurrencyBalance on main simulation thread", true));
                items.push(MenuItem::sep("---Add Money---"));
                let amount = CASH_AMOUNTS[self.cash_amount_index.min(CASH_AMOUNTS.len() - 1)];
                items.push(MenuItem::slider("Amount", fmt_dollars(amount), Action::CycleCashAmount, "Left/right: $100, $1,000, $10,000, $100,000, $1,000,000", true));
                items.push(MenuItem::option("Grant Cash (Transaction)", Action::FitnessNative(F::GrantCash(amount)), "Game-owned reward for the active character; confirm balance before another batch", native_active && !busy));
                items.push(MenuItem::sep("---Transaction Diagnostics---"));
                items.push(MenuItem::tag("Transaction State", if busy { "Pending / cooldown".into() } else if native_active { "Ready".into() } else { "Disabled".into() }, "No automatic fallback or retry after an uncertain reward", true));
                items.push(MenuItem::tag("Last Result", tx.status.into(), tx.status, true));
                items.push(MenuItem::tag("Transaction ID", tx.transaction.map(|id| format!("0x{id:08X}")).unwrap_or("None".into()), "ID returned by the game-owned reward worker", true));
                items.push(MenuItem::tag("Balance / Expected", match (tx.observed, tx.expected) {
                    (Some(actual), Some(expected)) => format!("{} / {}", fmt_dollars(actual), fmt_dollars(expected)),
                    _ => "Not available".into(),
                }, "Last observed inventory reward balance compared with target", true));
            }

            SubmenuId::WardrobeOutfits => {
                let ped_spec = PreviewSpec {
                    kind: PreviewKind::Ped,
                    title: format!("Outfit Reroll #{}", self.wardrobe_seed),
                    subtitle: "Native MetaPed & Variation Controls".into(),
                    badge: "WARDROBE".into(),
                    exact_slug: format!("outfit_seed_{}", self.wardrobe_seed),
                    hash_hex: String::new(),
                    category_slug: "metro_npc".into(),
                };
                items.push(MenuItem::sep(&format!("---Story Mode Outfits ({} Live)---", self.live_outfits.len())));
                let active_h = hook::active_outfit_handle();
                let active_id_lbl = if let Some(pos) =
                    self.live_outfits.iter().position(|o| active_h != 0 && o.handle == active_h)
                {
                    format!("#{pos} / {} (0x{active_h:08X})", self.live_outfits.len())
                } else if active_h != 0 {
                    format!("0x{active_h:08X}")
                } else if !self.live_outfits.is_empty() {
                    let cur = &self.live_outfits[self.active_outfit_idx % self.live_outfits.len()];
                    format!("#{} / {} (0x{:08X})", self.active_outfit_idx, self.live_outfits.len(), cur.handle)
                } else {
                    "Not Scanned".into()
                };
                items.push(MenuItem::tag("Active Outfit ID", active_id_lbl, "Currently worn MetaPed outfit numeric index & 32-bit hash", true));
                items.push(MenuItem::option(
                    "Apply Outfit by Numeric ID / Hash...",
                    Action::OpenTextPrompt(TextPromptKind::ApplyOutfitById),
                    "Type an exact outfit index (e.g. 15 or #60), hex hash (0x9859C3DD), or outfit name!",
                    true,
                ));
                let scan_o_lbl = if self.live_outfits.is_empty() {
                    "Scan Live Story Outfits (MetaPed)".into()
                } else {
                    format!("Rescan Story Outfits ({} Found)", self.live_outfits.len())
                };
                items.push(MenuItem::option(&scan_o_lbl, Action::ScanLiveOutfits, "Walks g_MetaPedOutfitStore to list all real outfits for your active character skin!", true));
                if !self.live_outfits.is_empty() {
                    let cur_idx = self.active_outfit_idx % self.live_outfits.len();
                    let cur_o = &self.live_outfits[cur_idx];
                    items.push(MenuItem::slider(
                        "Outfit Numeric ID Stepper",
                        format!("#{cur_idx} / {} (0x{:08X})", self.live_outfits.len(), cur_o.handle),
                        Action::CycleLiveOutfit,
                        "Left/Right steps exact numeric outfit ID (#0..#N-1) & applies immediately live!",
                        true,
                    ));
                    for (idx, o) in self.live_outfits.iter().enumerate() {
                        items.push(MenuItem::option(
                            &format!("#{idx:03} — {} [0x{:08X}]", o.name, o.handle),
                            Action::ApplyLiveOutfit(idx),
                            &format!("Apply live MetaPed outfit ID #{idx} (hash 0x{:08X}, preset #{})", o.handle, o.preset_idx),
                            true,
                        ));
                    }
                }
                items.push(MenuItem::sep("---Variation Randomizer---"));
                items.push(MenuItem::option("Randomize Outfit (Full Reroll)", Action::RandomizeWardrobe, "Streams & applies a random valid Story Mode MetaPed outfit live on your character!", true).with_preview_spec(ped_spec.clone()));
                items.push(MenuItem::slider("Wardrobe Preset Index", format!("Preset #{}", self.wardrobe_seed), Action::AdjustWardrobeSeed, "Steps deterministically across live Story Mode MetaPed outfit presets!", true).with_preview_spec(ped_spec.clone()));
                items.push(MenuItem::option("Re-Apply Outfit Variation", Action::ApplyWardrobeSeed, "Applies the selected deterministic Story Mode MetaPed outfit preset live!", true).with_preview_spec(ped_spec));
                items.push(MenuItem::sep("---Quick Actions & Saved---"));
                items.push(MenuItem::option("Save Outfit Entry... (.json)", Action::OpenTextPrompt(TextPromptKind::SaveOutfit), "Saves current wardrobe mode entry to menyooStuff/Outfits/<name>.json", true));
                items.push(MenuItem::sep(&format!("---Saved Outfits ({})---", self.saved_outfits.len())));
                if self.saved_outfits.is_empty() {
                    items.push(MenuItem::tag("No Saved Outfits Yet", "Empty".into(), "Choose 'Save Outfit Entry...' above to build your wardrobe!", true));
                } else {
                    for (idx, name) in self.saved_outfits.iter().enumerate() {
                        items.push(MenuItem::option(
                            name,
                            Action::LoadSavedOutfit(idx),
                            "Loads & applies saved deterministic outfit from menyooStuff/Outfits/",
                            true,
                        ).with_preview_spec(PreviewSpec {
                            kind: PreviewKind::Ped,
                            title: name.clone(),
                            subtitle: "Saved Wardrobe Outfit".into(),
                            badge: "OUTFIT".into(),
                            exact_slug: slugify(name),
                            hash_hex: String::new(),
                            category_slug: "metro_npc".into(),
                        }));
                    }
                }
            }

            SubmenuId::PlayerModelChanger => {
                const SKIN_FILTERS: &[&str] = &[
                    "All Live Skins",
                    "Story & Player Skins",
                    "NPCs & Civilians",
                    "Animals & Wildlife",
                ];
                let filter_lbl = SKIN_FILTERS[self.skin_filter_idx % SKIN_FILTERS.len()];
                items.push(MenuItem::sep("---Active Player Skin---"));
                items.push(MenuItem::tag("Active Skin", self.active_skin_label.clone(), "Last confirmed playable ped model", true));
                let skin_ready = hook::skin_backend_available(&self.rvas);
                items.push(MenuItem::tag("Skin Backend", hook::skin_backend_label(&self.rvas).into(),
                    "Mapped RVA preferred. Experimental native path uses async streaming and model readback.", true));
                if crate::native_fitness::skin_busy() {
                    items.push(MenuItem::tag("Swap Status", "Pending / cleanup".into(), "Resume gameplay; do not switch characters.", true));
                }
                if hook::orig_player_skin_hash64() != 0 {
                    items.push(MenuItem::option(
                        "Restore Original Character",
                        Action::RestoreOriginalSkin,
                        "Restore the saved model for the same Story Mode protagonist.",
                        skin_ready,
                    ));
                }
                items.push(MenuItem::submenu(
                    "Current Skin Outfits & Clothing",
                    SubmenuId::WardrobeOutfits,
                    "Browse & apply clothing/outfits by ID or preset for whichever skin you are wearing!",
                    true,
                ));
                items.push(MenuItem::sep("---Browse & Swap Playable Skins---"));
                let scan_lbl = if self.live_peds.is_empty() {
                    "Scan Live Playable Ped Skins".into()
                } else {
                    format!("Rescan Live Skins ({} Found)", self.live_peds.len())
                };
                items.push(MenuItem::option(&scan_lbl, Action::ScanLivePeds, "Scans all live ped models from the engine's model catalog!", true));
                items.push(MenuItem::slider("Skin Category Filter", filter_lbl.into(), Action::CycleSkinFilter, "Filter between Story/Player skins, NPCs/Civilians, Animals, or All", true));
                let search_lbl = if self.skin_search.is_empty() {
                    "Search Skins...".into()
                } else {
                    format!("Search: \"{}\"", self.skin_search)
                };
                items.push(MenuItem::option(&search_lbl, Action::OpenTextPrompt(TextPromptKind::SkinSearch), "Filter playable skins by name or hex hash", true));
                if !self.skin_search.is_empty() {
                    items.push(MenuItem::option("Clear Skin Search", Action::ClearSkinSearch, "Show all scanned skins", true));
                }
                items.push(MenuItem::option(
                    "Become Skin by Hash / Name...",
                    Action::OpenTextPrompt(TextPromptKind::CustomSkinHash),
                    "Enter a 64-bit hex model hash or scanned ped name; avoid scripted scenes.",
                    skin_ready,
                ));
                if !self.live_peds.is_empty() {
                    let needle = self.skin_search.to_ascii_lowercase();
                    let fidx = self.skin_filter_idx % SKIN_FILTERS.len();
                    let mut shown = 0usize;
                    items.push(MenuItem::sep(&format!("---Playable Skins ({})---", self.live_peds.len())));
                    for (idx, p) in self.live_peds.iter().enumerate() {
                        let nlo = p.name.to_ascii_lowercase();
                        let is_player = nlo.contains("player");
                        let is_animal = nlo.contains("animal") || nlo.contains("bird") || nlo.contains("dog") || nlo.contains("cat") || nlo.contains("fish") || nlo.contains("gator") || nlo.contains("deer") || nlo.contains("shark");
                        let cat_ok = match fidx {
                            1 => is_player,
                            2 => !is_player && !is_animal,
                            3 => is_animal,
                            _ => true,
                        };
                        if !cat_ok {
                            continue;
                        }
                        if !needle.is_empty()
                            && !nlo.contains(&needle)
                            && !format!("{:016x}", p.hash64).contains(&needle)
                        {
                            continue;
                        }
                        shown += 1;
                        items.push(MenuItem::option(
                            &format!("Become: {}", p.name),
                            Action::BecomePlayerSkin(idx),
                            &format!("Request model {} (0x{:016X}); verify the result in gameplay.", p.name, p.hash64),
                            skin_ready,
                        ));
                    }
                    if shown == 0 {
                        items.push(MenuItem::tag("No Skins Match Filter", "0 Found".into(), "Clear search or switch Skin Category Filter above.", true));
                    }
                }
            }

            SubmenuId::PlayerBodyPhysique => {
                let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
                let morph = hook::morph_available(&self.rvas);
                let scale = hook::physique_scale_available(&self.rvas);
                let view = hook::physique_view(base, &self.rvas);
                let count = hook::physique_preset_count(base, &self.rvas);
                items.push(MenuItem::sep("---Fat, Muscle & Height---"));
                items.push(MenuItem::tag("GPU Sculptor", hook::gpu_sculpt_status(),
                    "Experimental three low-level upload detours; visual-only. Reset before switching skin or reloading.", true));
                items.push(MenuItem::tag("Skinning RVA keys", format!("{}/15", self.rvas.skinning_rva_count()),
                    "Mapped config keys only; nonzero values are not proof of support.", true));
                items.push(MenuItem::option("Check Skinning RVAs", Action::InspectSkinningRvas,
                    "Read-only check of nine upstream CALL targets and two helper addresses; no memory writes.", true));
                items.push(MenuItem::tag("Sample Bone Plan", hook::skinning_plan_status(base, &self.rvas),
                    "Last fixed +1 Fat / +1 Muscle sample for the current player. Counts are not visual changes.", true));
                items.push(MenuItem::option("Inspect Skinning Plan (Experimental)", Action::InspectSkinningPlan,
                    "Opt-in getter ABI test on main tick. Reads skeleton and computes a sample; no transform writes.", hook::skinning_plan_available(&self.rvas)));
                let gpu = hook::gpu_sculpt_available(&self.rvas);
                let values = if gpu { hook::gpu_sculpt_values(base, &self.rvas) } else { None };
                items.push(MenuItem::slider("GPU Body Fat (Experimental)", values.map_or("Unavailable / busy".into(), |(f,_)| format!("{f:+.2}")), Action::AdjustGpuFat,
                    "Render-only fat. Requires successful sample plan and explicit config opt-in.", gpu));
                items.push(MenuItem::slider("GPU Body Muscle (Experimental)", values.map_or("Unavailable / busy".into(), |(_,m)| format!("{m:+.2}")), Action::AdjustGpuMuscle,
                    "Render-only muscle. Separate from expression morphs and Fitness stats.", gpu));
                items.push(MenuItem::option("Reset GPU Sculptor", Action::ResetGpuSculptor,
                    "Cancel pending plans, stop new temporary bone edits; in-flight upload must finish.", true));
                items.push(MenuItem::tag("Morph RVAs", if morph { "Mapped".into() } else { "Missing".into() },
                    "Requires body_morph_table, body_morph_count, set_ped_metaped_expr and ped identity RVAs.", true));
                items.push(MenuItem::tag("Height RVAs", if scale { "Mapped".into() } else { "Missing".into() },
                    "Requires get_ped_metabolism_comp and ped_set_scale_metab.", true));
                items.push(MenuItem::slider("Body Fat (Skinny..Heavy)",
                    view.fat.map_or("Not set".into(), |v| format!("{v:+.2}")), Action::AdjustBodyFat,
                    "Issued fat value for this ped, not a live readback.", morph));
                items.push(MenuItem::slider("Body Muscle (Lean..Jacked)",
                    view.muscle.map_or("Not set".into(), |v| format!("{v:+.2}")), Action::AdjustBodyMuscle,
                    "Issued muscle value for this ped, not a live readback.", morph));
                items.push(MenuItem::slider("Body Height / Scale",
                    view.scale.map_or("Not set".into(), |v| format!("{v:.2}x")), Action::AdjustBodyPhysiqueScale,
                    "Issued height multiplier for this ped, not a live readback.", scale));
                items.push(MenuItem::toggle("Lock Physique Across Outfits", view.locked, Action::ToggleLockPhysique,
                    "Reapply only recorded edits to the exact same ped/model; unlock on identity change.", view.locked || view.has_edits));
                items.push(MenuItem::sep("---Quick Physique Presets---"));
                let quick = morph && scale;
                items.push(MenuItem::option("Preset: Skinny / Lean", Action::ApplyPhysiqueQuickPreset(0), "Fat -1.00 | Muscle 0.00 | Scale 1.00x", quick));
                items.push(MenuItem::option("Preset: Athletic / Fit", Action::ApplyPhysiqueQuickPreset(1), "Fat -0.25 | Muscle +0.75 | Scale 1.00x", quick));
                items.push(MenuItem::option("Preset: Shredded / Ripped", Action::ApplyPhysiqueQuickPreset(2), "Fat -0.75 | Muscle +1.25 | Scale 1.00x", quick));
                items.push(MenuItem::option("Preset: Bodybuilder / Jacked", Action::ApplyPhysiqueQuickPreset(3), "Fat +0.20 | Muscle +1.60 | Scale 1.05x", quick));
                items.push(MenuItem::option("Preset: Heavy / Max Fat", Action::ApplyPhysiqueQuickPreset(4), "Fat +1.40 | Muscle 0.00 | Scale 1.00x", quick));
                items.push(MenuItem::option("Preset: Absolute Unit (Hulk)", Action::ApplyPhysiqueQuickPreset(5), "Fat +0.85 | Muscle +1.75 | Scale 1.25x", quick));
                items.push(MenuItem::option("Reset Body to Neutral", Action::ResetBodyPhysique, "Issue neutral values for available mapped axes; disable lock. Not original-value restoration.", morph || scale));
                items.push(MenuItem::sep("---Engine Body Build Presets---"));
                items.push(MenuItem::slider("Select Engine Body Build",
                    if count == 0 { "Unavailable".into() } else { format!("#{} / {}", self.body_preset_idx.min(count - 1), count) },
                    Action::CycleNativeBodyPreset, "Select a runtime preset without applying it.", morph && count != 0));
                items.push(MenuItem::option("Apply Selected Engine Build", Action::ApplyNativeBodyPreset,
                    "Apply supported unisex morph axes; no gender-specific mapping guessed.", morph && count != 0));
            }

            SubmenuId::PlayerAnimations => {
                let carry_on = (hook::active_loop_mask_ex() & hook::LOOP_EX_CARRY_PED) != 0;
                items.push(MenuItem::sep("---World Scenarios & Emotes---"));
                items.push(MenuItem::option("Use Nearest World Scenario", Action::PlayerEmoteAction(0), "Native TASK_USE_NEAREST_SCENARIO_TO_POS (sit, lean, ATM, prop)!", true));
                items.push(MenuItem::option("Hands Up / Surrender", Action::PlayerEmoteAction(1), "Native TASK_HANDS_UP on local player ped!", true));
                items.push(MenuItem::option("Guard / Watch Stance", Action::PlayerEmoteAction(2), "Native TASK_GUARD_CURRENT_POSITION stance!", true));
                items.push(MenuItem::option("Stealth / Crouch Stance", Action::PlayerEmoteAction(3), "Engages low-profile crouch stealth stance!", true));
                items.push(MenuItem::option("Prone / Low Crawl", Action::PlayerEmoteAction(4), "Drops into Sandbox Engine tactical low-crawl posture!", true));
                items.push(MenuItem::option("Play Dead / Ragdoll Drop", Action::PlayerEmoteAction(5), "Drops into instant ragdoll play-dead flop!", true));
                items.push(MenuItem::option("Clear Tasks / Stand Up", Action::PlayerEmoteAction(6), "Cancels active animation/stance immediately!", true));
                items.push(MenuItem::sep("---Sandbox Engine Tactical Ped Actions---"));
                items.push(MenuItem::option("Restrain / Zip-Tie Nearest Ped", Action::RestrainNearestPed, "Forces nearest NPC within 14m into surrender & locks them in place!", true));
                items.push(MenuItem::toggle("Body Carry Nearest Ped", carry_on, Action::ToggleCarryNearestPed, "Picks up / drops nearest NPC onto your shoulder (Sandbox Engine Body Carry)!", true));
            }

            SubmenuId::PlayerProofs => {
                const PROOFS: &[(u32, &str, &str)] = &[
                    (0, "Bullet Proof", "Immune to gunfire damage (eDamageProofFlags::Bullets = 0)"),
                    (1, "Fire Proof", "Immune to flames & burning (eDamageProofFlags::Flames = 1)"),
                    (2, "Collision Proof", "Immune to crash & fall impact (eDamageProofFlags::Collisions = 2)"),
                    (3, "Melee Proof", "Immune to melee & punches (eDamageProofFlags::Melee = 3)"),
                    (6, "Explosion Proof", "Immune to blast waves (eDamageProofFlags::Explosions = 6)"),
                    (11, "Projectile Proof", "Immune to rockets & grenades (eDamageProofFlags::Projectiles = 11)"),
                ];
                items.push(MenuItem::toggle("All-Proof God Mode", self.player_invincible, Action::TogglePlayerInvincible, "Requests native protection; original owned bits restored on disable/target change.", true));
                items.push(MenuItem::tag("Protection State", hook::protection_status(), "Tracked player/vehicle proof masks and ragdoll bit. Errors indicate missing handlers or unverified readback.", true));
                items.push(MenuItem::sep("---Individual Damage Proofs (LIVE)---"));
                for &(flag, name, desc) in PROOFS {
                    let on = (self.player_proofs_mask & (1u32 << flag)) != 0;
                    items.push(MenuItem::toggle(name, on, Action::TogglePlayerProof(flag), desc, true));
                }
            }

            SubmenuId::PedSpawner => {
                let (_, wep_name) = self.selected_ped_weapon();
                let role_lbl = PED_SPAWN_ROLES[(self.ped_spawn_role as usize) % PED_SPAWN_ROLES.len()];
                items.push(MenuItem::submenu("Play As Any Ped (Skin Changer)", SubmenuId::PlayerModelChanger, "Become any live ped skin/model from the game catalog instead of spawning an NPC!", true));
                items.push(MenuItem::toggle("Disable All NPCs (Ghost Town)", self.disable_all_npcs, Action::ToggleDisableAllNpcs, "Suppresses configured population; optional native scenario/ambient controls. Existing NPCs remain.", true));
                items.push(MenuItem::slider("Ped Density Multiplier", format!("{:.2}x", self.ped_density), Action::AdjustPedDensity, "Ped density 0..3x via mapped globals; optional script-native scenario/ambient supplement", true));
                items.push(MenuItem::sep("---Armed Squad & Combat AI (LIVE)---"));
                items.push(MenuItem::tag("Active Defenders", format!("{}", hook::bodyguard_count()), "Armed bodyguards in your squad protecting you & fighting threats", true));
                items.push(MenuItem::tag("Active Attackers", format!("{}", hook::attacker_count()), "Armed hostile hitmen actively hunting you & your defenders", true));
                items.push(MenuItem::slider("Spawn Role", role_lbl.into(), Action::CyclePedSpawnRole, "Choose whether newly spawned peds are Armed Defenders, Attackers or Neutral", true));
                items.push(MenuItem::slider("Squad Firearm", wep_name.clone(), Action::CyclePedWeapon, "Select live Sandbox Engine firearm given & equipped on spawned Defenders & Attackers!", true));
                items.push(MenuItem::toggle("Defender Invincibility", self.ped_spawn_invincible, Action::TogglePedSpawnInvincible, "Spawned Defending Bodyguards get native damage-proof God Mode", true));
                items.push(MenuItem::toggle("Bodyguards Follow Player", self.bodyguard_follow, Action::ToggleBodyguardFollow, "Auto-follows via TASK_FOLLOW_TO_OFFSET + warps stragglers to your flank", true));
                items.push(MenuItem::option("Summon Armed Bodyguard", Action::SpawnArmedDefender, "Spawns an armed Companion bodyguard in your player group who defends you!", true));
                items.push(MenuItem::option("Summon Armed Attacking Hitman", Action::SpawnArmedAttacker, "Spawns an armed HATES_PLAYER enemy with live TASK_COMBAT_PED targeting you!", true));
                items.push(MenuItem::option("Spawn Bodyguard Escort Car", Action::SpawnEscortConvoy, "Spawns an armored escort car + 2 armed Defenders who drive & escort you!", true));
                let ride_on = (hook::active_loop_mask_ex() & hook::LOOP_EX_ANIMAL_RIDE) != 0;
                items.push(MenuItem::option("Summon Tamed Pet Companion", Action::SummonPetCompanion, "Spawns an invincible friendly pet/companion ped that follows you!", true));
                items.push(MenuItem::toggle("Ride Nearest Ped (Mount)", ride_on, Action::ToggleRideNearestPed, "Classic Menyoo AnimalRiding: mount nearest ped & steer with WASD + Space!", true));
                items.push(MenuItem::option("Warp Into Nearest Train / Rail Car", Action::WarpToNearestTrain, "Scans g_VehiclePool up to 800m for a train/rail car and warps you aboard!", true));
                items.push(MenuItem::option("Spawn 3v3 3v3 Squad Shootout!", Action::SpawnGangWar3v3, "Spawns 3 Armed Defenders vs 3 Armed Attackers in an instant street shootout!", true));
                items.push(MenuItem::option("Clone Player (Defender Twin)", Action::ClonePlayerPed(1), "Spawns an armed invincible twin of your current player ped!", true));
                items.push(MenuItem::option("Clone Player (Evil Attacker)", Action::ClonePlayerPed(2), "Spawns an armed hostile twin of your current player ped!", true));
                items.push(MenuItem::toggle("Ped Riot Mode (All Brawl)", self.ped_riot_mode, Action::TogglePedRiot, "Turns nearby Sandbox NPCs hostile to each other with live TASK_COMBAT_PED!", true));
                items.push(MenuItem::sep("---Squad Orders & Cleanup---"));
                items.push(MenuItem::option("Order: Attack Nearest Threat", Action::CommandDefenders(0), "Orders all Defenders to engage the closest attacker or nearby hostile ped!", true));
                items.push(MenuItem::option("Order: Regroup & Follow Me", Action::CommandDefenders(1), "Orders all Defenders into tight formation via TASK_FOLLOW_TO_OFFSET!", true));
                items.push(MenuItem::option("Order: Hold & Guard Position", Action::CommandDefenders(2), "Orders all Defenders to hold ground via TASK_GUARD_CURRENT_POSITION!", true));
                items.push(MenuItem::option("Order: Hands Up (Surrender)", Action::CommandDefenders(3), "Orders Defenders to put their hands up via TASK_HANDS_UP!", true));
                items.push(MenuItem::option("Arm All Defenders (Selected Gun)", Action::ArmAllBodyguards, "Equips all active Defending Bodyguards with your selected Squad Firearm!", true));
                items.push(MenuItem::option("Dismiss All Attackers", Action::ClearAttackers, "Safely removes all spawned hostile Attackers via DestroyEntity", true));
                items.push(MenuItem::option("Dismiss All Defenders", Action::ClearBodyguards, "Safely removes all spawned Defending Bodyguards via DestroyEntity", true));
                items.push(MenuItem::sep("---Ped Model Catalog---"));
                let scan_lbl = if self.live_peds.is_empty() {
                    "Scan Live Sandbox Engine Ped Table".into()
                } else {
                    format!("Rescan Live Peds ({} Found)", self.live_peds.len())
                };
                items.push(MenuItem::option(&scan_lbl, Action::ScanLivePeds, "Walks g_PedPool & g_ModelInfoHashTable for live MI_TYPE_PED models!", true));
                let filter_lbl = if self.ped_search.is_empty() {
                    "Search Peds...".into()
                } else {
                    format!("Search: \"{}\"", self.ped_search)
                };
                items.push(MenuItem::option(&filter_lbl, Action::OpenTextPrompt(TextPromptKind::PedSearch), "Type to filter ped models by name or hash", true));
                if !self.ped_search.is_empty() {
                    items.push(MenuItem::option("Clear Ped Search", Action::ClearPedSearch, "Show full ped catalog", true));
                }
                if !self.live_peds.is_empty() {
                    items.push(MenuItem::sep(&format!("---Live Ped Models ({})---", self.live_peds.len())));
                    let needle = self.ped_search.to_ascii_lowercase();
                    for (idx, p) in self.live_peds.iter().enumerate() {
                        if !needle.is_empty()
                            && !p.name.to_ascii_lowercase().contains(&needle)
                            && !format!("{:016x}", p.hash64).contains(&needle)
                        {
                            continue;
                        }
                        items.push(MenuItem::option(
                            &p.name,
                            Action::SpawnLivePed { idx, bodyguard: self.ped_spawn_role == 1 },
                            &format!("Spawn {} as {} armed with {} (0x{:016X})", p.name, role_lbl, wep_name, p.hash64),
                            true,
                        ).with_preview_spec(PreviewSpec {
                            kind: PreviewKind::Ped,
                            title: p.name.clone(),
                            subtitle: format!("Hash 0x{:016X}  •  {}", p.hash64, role_lbl),
                            badge: "PED".into(),
                            exact_slug: slugify(&p.name),
                            hash_hex: format!("{:016x}", p.hash64),
                            category_slug: "metro_npc".into(),
                        }));
                    }
                }
            }

            SubmenuId::PlayerControls => {
                let look = crate::host_bridge::mouse_look_indicator();
                let fov_lbl = if self.cam_fov_deg <= 1.0 {
                    "Default (Unlocked)".into()
                } else {
                    format!("{:.0} deg", self.cam_fov_deg)
                };
                let veh_pov_lbl = match self.fp_veh_mode {
                    1 => "Hood Cam",
                    2 => "Bumper Cam",
                    _ => "Driver Seat",
                };
                items.push(MenuItem::sep("---First-Person Mode (LIVE)---"));
                items.push(MenuItem::toggle("First-Person Mode", self.first_person_mode, Action::ToggleFirstPerson, "Live First-Person POV on foot & in vehicles (uses native mouse/stick look!)", true));
                items.push(MenuItem::slider("First-Person FOV", format!("{:.0} deg", self.fp_fov_deg), Action::AdjustFpFov, "Vertical FOV while First-Person Mode is active (50 - 115 deg, default 82 deg)", true));
                items.push(MenuItem::slider("Vehicle FP View", veh_pov_lbl.into(), Action::CycleFpVehMode, "Camera position when driving in First-Person: Driver Seat / Hood Cam / Bumper Cam", true));
                items.push(MenuItem::slider("FP Eye Height", format!("{:+.2} m", self.fp_eye_z), Action::AdjustFpEyeZ, "Vertical eye height offset (+0.25m to +1.35m, default +0.66m)", true));
                items.push(MenuItem::slider("FP Forward Offset", format!("{:+.2} m", self.fp_fwd_off), Action::AdjustFpFwdOff, "Forward eye/lens offset (-0.35m to +0.85m, default +0.14m)", true));
                items.push(MenuItem::toggle("Auto-Hide Body In FP", self.fp_hide_ped, Action::ToggleFpHidePed, "Hides local player ped while in First-Person so hair/head never clips into lens", true));
                items.push(MenuItem::option("Reset First-Person Settings", Action::ResetFirstPersonSettings, "Restore default FP FOV (82 deg), Eye Height (+0.66m) & Driver Seat POV", true));
                items.push(MenuItem::sep("---Photo / Drone FreeCam (LIVE)---"));
                items.push(MenuItem::toggle("Detached Photo / Drone Cam", self.detached_cam_mode, Action::ToggleDetachedCam, "Flies camera freely using FreeCam Keybinds while your player stays in place!", true));
                items.push(MenuItem::toggle("Freeze World (Mannequin Photo Mode)", self.freeze_world_photo, Action::ToggleFreezeWorldPhoto, "Freezes nearby NPCs, traffic & world clock mid-action for cinematic Photo Cam shots!", true));
                items.push(MenuItem::slider("Camera Fly Speed", format!("{:.2}x", self.noclip_speed), Action::AdjustNoclipSpeed, "Adjust Detached Photo Cam & No-Clip flight speed (0.25x - 5.00x)", true));
                items.push(MenuItem::option("Teleport Player To Photo Cam", Action::TeleportPlayerToPhotoCam, "Warps your character/vehicle directly to the current Photo Cam position!", true));
                items.push(MenuItem::submenu("FreeCam Keybinds", SubmenuId::SettingsFreeCamBinds, "Rebind Forward/Back/Left/Right/Up/Down/Turbo/Toggle & AZERTY presets", true));
                items.push(MenuItem::sep("---Live Camera Vertical FOV---"));
                items.push(MenuItem::slider("Camera Vertical FOV", fov_lbl, Action::AdjustCameraFov, "Live cam_fov_deg override (35 deg Zoom - 115 deg Ultra-Wide, 0 = Default)!", true));
                items.push(MenuItem::option("Reset Default Camera FOV", Action::ResetCameraFov, "Unlocks camera FOV back to native Sandbox Engine gameplay default!", true));
                if !proxy {
                    items.push(MenuItem::sep("---PC Keyboard & Mouse---"));
                    items.push(MenuItem::toggle("PC Mouse-Look Mode", look, Action::ToggleMouseLookLive, "Toggle cursor-locked gameplay Mouse-Look (F9 / Mid-Click)", true));
                    items.push(MenuItem::slider("Mouse Sensitivity", format!("{:.2}", self.mouse_sens), Action::AdjustMouseSens, "Right-stick mouse-look speed multiplier", true));
                    items.push(MenuItem::slider("Mouse Deadzone Lift", format!("{:.2}", self.mouse_deadzone), Action::AdjustMouseDeadzone, "Inner right-stick deadzone compensation", true));
                    items.push(MenuItem::toggle("Invert Mouse Y-Axis", self.mouse_invert_y, Action::ToggleMouseInvertY, "Invert vertical camera look", true));
                    items.push(MenuItem::sep("---Input Assists---"));
                    items.push(MenuItem::toggle("Auto-Sprint Hold", self.auto_sprint, Action::ToggleAutoSprint, "Auto-holds sprint when pushing Left Stick forward", true));
                    items.push(MenuItem::toggle("Disable Controller Rumble", self.disable_rumble, Action::ToggleDisableRumble, "Mutes all XInput vibration motors", true));
                    items.push(MenuItem::option("Test Controller Rumble", Action::TestRumble, "Sends a 250ms dual-motor rumble pulse to slot 0", true));
                }
            }

            SubmenuId::VehicleOptions => {
                items.push(MenuItem::submenu("Sandbox Engine Fuel, Lights & Mods", SubmenuId::VehicleTechSystems, "Real-Time Fuel, Headlights/High-Beams/Siren, 4-Layer Wash, Nitrous/Turbo/Xenon & Car Jump!", true));
                items.push(MenuItem::submenu("Vehicle Spawner", SubmenuId::VehicleSpawner, "Auto-streaming All-Vehicles Sandbox Engine spawner + Spawn Inside & search", true));
                items.push(MenuItem::submenu("Menyoo Customs", SubmenuId::VehicleCustoms, "LIVE Primary & Secondary RGB, Mod Kit, Tint, Alpha, Plate, Power & Saved Rides", true));
                items.push(MenuItem::submenu("Extras (1-13) & Per-Channel Neon", SubmenuId::VehicleExtras, "Toggle Vehicle Extras #1-#13, Subwoofer (bit 25) & L/R/F/B Neon Tubes!", true));
                items.push(MenuItem::submenu("Vehicle Doors", SubmenuId::VehicleDoors, "Open All, Shut All, Pop Doors, Latch & per-door controls (LIVE)", true));
                items.push(MenuItem::submenu("Saved Vehicles", SubmenuId::SavedVehicles, "Save & load custom tuned rides from menyooStuff/Vehicles/*.json", true));
                items.push(MenuItem::sep("---Vehicle Tools (LIVE)---"));
                items.push(MenuItem::option("Fix & Clean Vehicle", Action::VehicleRepair, "Instantly repairs body, engine & washes dirt on main thread", true));
                items.push(MenuItem::option("Flip Vehicle Upright", Action::FlipVehicleUpright, "Levels vehicle right-side up & settles tires cleanly onto road", true));
                items.push(MenuItem::option("Warp Into Last Spawned Car", Action::WarpIntoLastVehicle, "Direct CPed->CVehicle driver-seat warp into your last spawned car!", true));
                items.push(MenuItem::option("Steal Nearest Car Instantly", Action::StealNearestVehicle, "Unlocks & warps you directly into the driver seat of the closest vehicle!", true));
                items.push(MenuItem::option("Launch Looked-At Car", Action::LaunchLookedAtVehicle, "Raycasts your crosshair and blasts the vehicle you're looking at skyward!", true));
                items.push(MenuItem::option("Explode Looked-At Car", Action::ExplodeLookedAtVehicle, "Raycasts your crosshair and detonates the vehicle you're looking at!", true));
                items.push(MenuItem::option("Toggle Vehicle Engine", Action::ToggleVehicleEngine, "Toggles vehicle engine state flag & callback on main thread", true));
                items.push(MenuItem::option("Delete Current Vehicle", Action::DeleteCurrentVehicle, "Safely exits & removes current/last spawned vehicle via DestroyEntity", true));
                items.push(MenuItem::toggle("Invincibility (God Mode)", self.veh_invincible, Action::ToggleVehInvincible, "Protection and auto-repair on verified current/last vehicle; restore old owned proof bits on target change.", true));
                items.push(MenuItem::tag("Protection State", hook::protection_status(), "P/V are tracked proof masks; R is the owned ragdoll bit. Not a complete game damage-state readout.", true));
                items.push(MenuItem::toggle("Invisible Vehicle", self.veh_invisible, Action::ToggleVehInvisible, "Tracks the exact current/last vehicle and releases it on target change.", true));
                items.push(MenuItem::tag("Visibility State", hook::visibility_status(), "Tracks issued alpha calls, not verified rendering.", true));
                items.push(MenuItem::toggle("Freeze Vehicle Position", self.veh_frozen, Action::ToggleVehFrozen, "Owns a freeze request for the current/last vehicle. Shares a lease with No-Clip.", true));
                items.push(MenuItem::tag("Freeze State", hook::local_freeze_status(), "Tracks issued local freeze calls; no verified original physics-state getter.", true));
                items.push(MenuItem::toggle("Auto-Flip Upright Loop", self.veh_auto_flip, Action::ToggleVehAutoFlip, "Automatically flips your car upright if it rolls upside-down!", true));
                items.push(MenuItem::toggle("Seatbelt", self.player_seatbelt, Action::ToggleSeatbelt, "LIVE CPedScriptConfigFlags + anti-windshield-eject while driving!", true));
                items.push(MenuItem::toggle("Auto-Repair Loop", self.veh_auto_repair, Action::ToggleVehAutoRepair, "Continuously repairs current vehicle on main game thread", true));
                items.push(MenuItem::toggle("Rainbow Paint Mode", self.veh_rainbow, Action::ToggleVehRainbow, "LIVE 30 Hz HSV rainbow shader paint cycle on vehicle!", true));
                items.push(MenuItem::toggle("Rainbow Underglow Neon", self.veh_rainbow_neon, Action::ToggleVehRainbowNeon, "LIVE 30 Hz HSV rainbow underglow neon cycle across all 4 tubes!", true));
                items.push(MenuItem::toggle("Bulletproof Tires", self.veh_bulletproof_tires, Action::ToggleVehBulletproofTires, "Native SET_VEHICLE_TYRES_CAN_BURST(false) on CVehicleWheelComp!", true));
                items.push(MenuItem::toggle("Drift / Low-Grip Tires", self.veh_drift_mode, Action::ToggleVehDriftMode, "Native SET_VEHICLE_REDUCE_GRIP(true) for effortless powerslides!", true));
                items.push(MenuItem::slider("Tire Grip Multiplier", format!("{:.2}x", self.veh_grip_mult), Action::AdjustVehGripMult, "1x releases the override and restores captured axle/engine values. Disable Drift first.", true));
                items.push(MenuItem::tag("Grip State", hook::grip_status(), "Tracked axle/engine baselines or native drift requests; see errors for unavailable layouts.", true));
                let tow_on = (hook::active_loop_mask_ex() & hook::LOOP_EX_VEH_TOW_MAGNET) != 0;
                let grav_lbl = VEH_GRAVITY_PRESETS[self.veh_gravity_idx % VEH_GRAVITY_PRESETS.len()].1;
                items.push(MenuItem::slider("Vehicle Gravity", grav_lbl.into(), Action::AdjustVehGravity, "Native vehicle gravity: Zero-G (0.0), Moon (2.45), Earth (9.8), Super-Glue (29.4)!", true));
                items.push(MenuItem::slider("Engine Power Multiplier", format!("{:.2}x", self.veh_power_mult), Action::AdjustVehPowerMult, "LIVE acceleration & top-speed thrust multiplier while driving (0.5x - 10.0x)", true));
                items.push(MenuItem::slider("Max Speed Uncap", format!("{:.0} m/s", self.veh_max_speed), Action::AdjustVehMaxSpeed, "Top-speed cap ceiling (20 - 220 m/s, ~492 MPH max)!", true));
                items.push(MenuItem::slider("Lowered Stance / Slam", format!("{:+.2} m", self.veh_slam_z), Action::AdjustVehSlamZ, "Lower or raise ride height suspension stance (-0.35m Slam to +0.35m Lift)!", true));
                items.push(MenuItem::toggle("Slipstream Draft Boost", self.veh_slipstream, Action::ToggleVehSlipstream, "Automatic nitro draft surge when tailgating traffic at speed!", true));
                items.push(MenuItem::toggle("Vehicle Tow / Winch Magnet", tow_on, Action::ToggleVehTowMagnet, "Hooks & tows the nearest vehicle behind your rear bumper!", true));
                items.push(MenuItem::toggle("PTFX Wheel Fire / Steam Trails", self.veh_wheel_fire_ptfx, Action::ToggleVehWheelFirePtfx, "Streams fiery exhaust / steam trails from both rear tires!", true));
                items.push(MenuItem::toggle("High-Security Lock / Unlock", self.veh_locked, Action::ToggleVehLockState, "Native veh_set_lock_flag: unlocks ANY locked car or locks your ride!", true));
                items.push(MenuItem::toggle("Engine Power (Native On/Off)", self.veh_engine_on, Action::ToggleVehEnginePower, "Native veh_set_engine_bit_220 ([eng+0x220] bit 29) engine power switch!", true));
                items.push(MenuItem::toggle("Engine Integrity (Healthy)", self.veh_alarm_on, Action::ToggleVehAlarm, "Native [eng+0x224] bit 4: ON = healthy engine, OFF = disable/destroy engine!", true));
                items.push(MenuItem::toggle("Vehicle Radio Mute", self.veh_radio_muted, Action::ToggleVehRadioMute, "Native veh_set_engine_bit_228 radio mute toggle!", true));
                items.push(MenuItem::option("Ignite Vehicle Engine", Action::IgniteVehicleEngine, "Ignites engine bay flames on current/last vehicle!", true));
                items.push(MenuItem::toggle("Horn Boost (E / L3)", self.veh_horn_boost, Action::ToggleVehHornBoost, "Hold Horn (E or L3) for instant forward rocket boost!", true));
                items.push(MenuItem::toggle("Vehicle Weapons (Fire/Horn)", self.veh_weapons, Action::ToggleVehWeapons, "Fire explosive rockets ahead of your vehicle with LMB / E / L3!", true));
                items.push(MenuItem::toggle("Vehicle Fly Mode", self.veh_fly, Action::ToggleVehFly, "Fly your car across Metro (W/S + Space/Ctrl + Shift turbo)!", true));
                items.push(MenuItem::toggle("Drive On Water", self.veh_drive_on_water, Action::ToggleVehDriveOnWater, "Classic Menyoo Jesus-car mode: glide across oceans & canals smoothly!", true));
                items.push(MenuItem::slider("Water Plane Height", format!("{:.1} m", self.water_plane_z), Action::AdjustWaterPlaneZ, "Adjust Drive-On-Water / Sky-Highway elevation (-5.0m to +25.0m)", true));
                items.push(MenuItem::toggle("Drive On Walls (Downforce)", self.veh_super_downforce, Action::ToggleVehSuperDownforce, "Super downforce along vehicle -up axis so cars grip steep ramps & walls!", true));
                items.push(MenuItem::toggle("Phantom Wedge / Ramp Plow", self.veh_ramp_plow, Action::ToggleVehRampPlow, "Blasts oncoming traffic skyward & out of your path while driving!", true));
                items.push(MenuItem::sep("---Auto-Pilot AI Driver (LIVE)---"));
                items.push(MenuItem::option("Auto-Pilot: Drive Waypoint", Action::AutoPilotDriveToWaypoint, "Native TASK_VEHICLE_DRIVE_TO_COORD drives your car to the map waypoint!", true));
                items.push(MenuItem::option("Auto-Pilot: Cruise Metro", Action::AutoPilotDriveWander, "Native TASK_VEHICLE_DRIVE_WANDER for hands-free scenic cruising!", true));
                items.push(MenuItem::option("Auto-Pilot: Stop / Cancel", Action::AutoPilotStop, "Cancels active AI Auto-Pilot driving immediately (CLEAR_PED_TASKS)", true));
                items.push(MenuItem::slider("Auto-Pilot Speed", format!("{:.0} m/s", self.autopilot_speed), Action::AdjustAutoPilotSpeed, "Target Auto-Pilot cruise speed (12 - 85 m/s)", true));
                items.push(MenuItem::slider("Auto-Pilot Style", AUTOPILOT_STYLES[(self.autopilot_style as usize) % AUTOPILOT_STYLES.len()].into(), Action::CycleAutoPilotStyle, "Driving behavior: Normal / Careful / Rush / Ignore Red Lights", true));
                if !proxy {
                    items.push(MenuItem::toggle("Auto-Drive Cruise (RT)", self.auto_drive, Action::ToggleAutoDrive, "Holds Right Trigger smoothly for highway cruising", true));
                }
                items.push(MenuItem::toggle("Speedometer HUD", self.cfg.display_speedo, Action::ToggleDisplaySpeedo, "Bottom-right MPH/KPH speedometer gauge", true));
                items.push(MenuItem::sep("---Vehicle Stunts & Launches---"));
                items.push(MenuItem::option("Stunt: Nitro Boost Forward", Action::VehicleStunt(0), "Blasts your vehicle forward at 36 m/s!", true));
                items.push(MenuItem::option("Stunt: Reverse Slam (-26 m/s)", Action::VehicleStunt(1), "Slams your vehicle backward at high speed!", true));
                items.push(MenuItem::option("Stunt: Sky Launch (+22 m/s)", Action::VehicleStunt(2), "Launches your vehicle high into the Metro City skyline!", true));
                items.push(MenuItem::option("Stunt: Side Barrel Kick", Action::VehicleStunt(3), "Kicks vehicle sideways & upward for mid-air stunt rolls!", true));
            }

            SubmenuId::VehicleTechSystems => {
                let d = hook::live_diag_snapshot();
                let fuel_str = if d.veh_fuel_max > 0.01 {
                    let pct = ((d.veh_fuel_cur / d.veh_fuel_max) * 100.0).clamp(0.0, 100.0);
                    format!("{:.0}% ({:.1}/{:.1})", pct, d.veh_fuel_cur, d.veh_fuel_max)
                } else {
                    "Ready (Refill to Read)".into()
                };
                let smoke_prev = Rgba::new(self.veh_smoke_rgb[0], self.veh_smoke_rgb[1], self.veh_smoke_rgb[2], 255);
                items.push(MenuItem::sep("---Sandbox Engine Real-Time Fuel & Wash---"));
                items.push(MenuItem::tag("Live Fuel Tank", fuel_str, "Live Sandbox Engine CVehicleFuelComp fuel readout", true));
                items.push(MenuItem::option("Refill Fuel Tank (100%)", Action::RefillVehicleFuel, "Tops up main fuel float & all auxiliary fuel tanks via CVehicleFuelComp!", true));
                items.push(MenuItem::toggle("Infinite Fuel Loop", self.veh_inf_fuel, Action::ToggleVehInfFuel, "Refills only non-full verified fuel tanks; does not change consumption rate.", true));
                items.push(MenuItem::slider("Fuel Burn Rate", format!("{:.2}x", self.veh_fuel_rate), Action::AdjustVehFuelRate, "0x stops burn; 1x releases the override and restores the original rate.", true));
                items.push(MenuItem::tag("Fuel Rate State", hook::fuel_rate_status(), "Tracked consumption baseline or component/setter error.", true));
                items.push(MenuItem::option("4-Layer Super Wash", Action::SuperWashVehicle, "Wipes dirt, mud, blood & snow layers cleanly off vehicle!", true));
                items.push(MenuItem::sep("---Driving Hax (Classic Menyoo)---"));
                items.push(MenuItem::toggle("Car Jump (Space / RB)", self.veh_car_jump, Action::ToggleVehCarJump, "Press Spacebar or RB while driving to bunny-hop over traffic!", true));
                items.push(MenuItem::toggle("Instant Super Brake (X / LT+A)", self.veh_super_brake, Action::ToggleVehSuperBrake, "Hold X or Gamepad LT+A while driving for instantaneous zero-skid full stop!", true));
                items.push(MenuItem::toggle("Sticky Tires / Downforce", self.veh_sticky_tires, Action::ToggleVehStickyTires, "Applies extra road-hugging downforce while accelerating!", true));
                items.push(MenuItem::option("Vehicle Hop Now (+10.5 m/s)", Action::VehicleHopNow, "Launches current/last vehicle upward immediately!", true));
                items.push(MenuItem::option("Instant Full Stop Now", Action::VehicleInstantStop, "Zeroes vehicle velocity immediately!", true));
                items.push(MenuItem::sep("---Headlights, Siren & Lighting---"));
                items.push(MenuItem::toggle("Headlights Override", self.veh_headlights, Action::ToggleVehHeadlights, "LIVE toggles headlight channel via CVehicleEngineComp lighting buffer!", true));
                items.push(MenuItem::toggle("High Beams Override", self.veh_high_beams, Action::ToggleVehHighBeams, "LIVE toggles high-beam channel via CVehicleEngineComp lighting buffer!", true));
                items.push(MenuItem::toggle("Aux / Interior Lights", self.veh_aux_lights, Action::ToggleVehAuxLights, "Calls native veh_set_lights_ex on CVehicleEngineComp!", true));
                items.push(MenuItem::toggle("Emergency Siren / Beacon", self.veh_siren, Action::ToggleVehSiren, "Calls native veh_set_siren toggling emergency lights & siren!", true));
                items.push(MenuItem::slider("Headlight Brightness", format!("{:.1}x", self.veh_light_mult), Action::AdjustVehLightMult, "LIVE scales headlight beam intensity (0.5x - 10.0x)!", true));
                items.push(MenuItem::slider("Light Channel Mode", format!("Mode #{}", self.veh_light_mode), Action::AdjustVehLightMode, "Sets native light channel mode (0 - 4) via veh_set_light_mode!", true));
                items.push(MenuItem::sep("---Hardware Performance Mods---"));
                const MOD_BITS: &[(u32, &str, &str)] = &[
                    (24, "Turbo Tuning (Mod 24)", "Toggles eVehicleModType::Turbo bit & commits variation!"),
                    (23, "Nitrous System (Mod 23)", "Toggles eVehicleModType::Nitrous bit & commits variation!"),
                    (25, "Subwoofer System (Mod 25)", "Toggles eVehicleModType::Subwoofer bit & commits variation!"),
                    (28, "Xenon Headlights (Mod 28)", "Toggles eVehicleModType::XenonLights bit & commits variation!"),
                    (27, "Hydraulics Kit (Mod 27)", "Toggles eVehicleModType::Hydraulics bit & commits variation!"),
                    (29, "Fire Retardant (Mod 29)", "Toggles eVehicleModType::FireRetardent bit & commits variation!"),
                    (26, "Custom Tire Smoke (Mod 26)", "Toggles eVehicleModType::TyreSmoke bit & commits variation!"),
                ];
                for &(bit, lbl, desc) in MOD_BITS {
                    let on = (self.veh_mod_bits_mask & (1u64 << bit)) != 0;
                    items.push(MenuItem::toggle(lbl, on, Action::ToggleVehModBit(bit), desc, true));
                }
                items.push(MenuItem::sep("---Tire Smoke / Accent RGB---"));
                items.push(MenuItem::slider("Tire Smoke Red", format!("{}", self.veh_smoke_rgb[0]), Action::AdjustVehSmokeR, "Custom Tire Smoke / Accent Red channel (0 - 255)", true).with_preview(smoke_prev));
                items.push(MenuItem::slider("Tire Smoke Green", format!("{}", self.veh_smoke_rgb[1]), Action::AdjustVehSmokeG, "Custom Tire Smoke / Accent Green channel (0 - 255)", true).with_preview(smoke_prev));
                items.push(MenuItem::slider("Tire Smoke Blue", format!("{}", self.veh_smoke_rgb[2]), Action::AdjustVehSmokeB, "Custom Tire Smoke / Accent Blue channel (0 - 255)", true).with_preview(smoke_prev));
            }

            SubmenuId::VehicleSpawner => {
                let status = if hook::vehicle_spawn_uncertain() { "Restart required" }
                    else if hook::has_pending_spawn() { "Pending" }
                    else if !hook::is_installed() { "Hook off" } else { "Idle" };
                items.push(MenuItem::tag("Spawn Status", status.into(), "Model streaming and verified handle/model callback; unresolved callbacks block further spawning.", true));
                let scan_lbl = if self.live_vehicles.is_empty() {
                    "Scan Live Sandbox Engine Vehicle Table".into()
                } else {
                    format!("Rescan Live Vehicles ({} Found)", self.live_vehicles.len())
                };
                items.push(MenuItem::option(&scan_lbl, Action::ScanLiveVehicles, "Walks g_ModelInfoHashTable in live RAM to discover ALL Sandbox Engine vehicles!", true));
                let cat_lbl = VEHICLE_CATEGORIES[self.veh_category_idx % VEHICLE_CATEGORIES.len()];
                items.push(MenuItem::slider("Vehicle Category", cat_lbl.into(), Action::CycleVehicleCategory, "Filter by Cars, Bikes, Boats, Helicopters, Planes, Trains or Built-Ins", true));
                let filter_lbl = if self.vehicle_search.is_empty() {
                    "Search Vehicles...".into()
                } else {
                    format!("Search: \"{}\"", self.vehicle_search)
                };
                items.push(MenuItem::option(&filter_lbl, Action::OpenTextPrompt(TextPromptKind::VehicleSearch), "Type on keyboard to filter vehicles by name or hash", true));
                if !self.vehicle_search.is_empty() {
                    items.push(MenuItem::option("Clear Search Filter", Action::ClearVehicleSearch, "Show full vehicle catalog", true));
                }
                items.push(MenuItem::option("Input Model Hash64...", Action::OpenTextPrompt(TextPromptKind::SpawnHash64), "Type any 64-bit Sandbox Engine model hash to auto-stream & spawn live", true));
                items.push(MenuItem::toggle("Spawn Inside Vehicle", self.cfg.spawn_inside_vehicle, Action::ToggleSpawnInsideVehicle, "Automatically warps player into the driver's seat right after spawn!", true));
                items.push(MenuItem::toggle("Keep Previous Spawned Cars", self.cfg.keep_spawned_vehicles, Action::ToggleKeepSpawnedVehicles, "Detaches previous cheat vehicle handle so spawning doesn't delete your last car", true));

                let needle = self.vehicle_search.to_ascii_lowercase();
                let show_all = self.veh_category_idx == 0;
                if !self.live_vehicles.is_empty() && cat_lbl != "Built-In Cheats" {
                    let mut last_cat = "";
                    for (idx, v) in self.live_vehicles.iter().enumerate() {
                        if !show_all && v.category != cat_lbl {
                            continue;
                        }
                        if !needle.is_empty()
                            && !v.name.to_ascii_lowercase().contains(&needle)
                            && !v.category.to_ascii_lowercase().contains(&needle)
                            && !format!("{:016x}", v.hash64).contains(&needle)
                        {
                            continue;
                        }
                        if v.category != last_cat {
                            items.push(MenuItem::sep(&format!("---{}---", v.category)));
                            last_cat = v.category.as_str();
                        }
                        let cat_slug = vehicle_category_slug(&v.category, &v.name);
                        items.push(MenuItem::option(
                            &v.name,
                            Action::SpawnLiveVehicle(idx),
                            &format!("LIVE {} (0x{:016X}) — auto-streams & spawns in-game!", v.category, v.hash64),
                            true,
                        ).with_preview_spec(PreviewSpec {
                            kind: PreviewKind::Vehicle,
                            title: v.name.clone(),
                            subtitle: format!("{}  •  0x{:08X}", v.category, (v.hash64 >> 32) as u32),
                            badge: cat_slug.to_ascii_uppercase(),
                            exact_slug: slugify(&v.name),
                            hash_hex: format!("{:016x}", v.hash64),
                            category_slug: cat_slug.into(),
                        }));
                    }
                } else if self.live_vehicles.is_empty() && cat_lbl != "Built-In Cheats" {
                    items.push(MenuItem::sep("---Metro Classics (Launch Game to Scan All)---"));
                    for (idx, (name, cat)) in VEHICLE_CATALOG.iter().enumerate() {
                        if !needle.is_empty()
                            && !name.to_ascii_lowercase().contains(&needle)
                            && !cat.to_ascii_lowercase().contains(&needle)
                        {
                            continue;
                        }
                        let cat_slug = vehicle_category_slug(cat, name);
                        items.push(MenuItem::option(
                            name,
                            Action::SpawnVehicle(idx),
                            &format!("Class: {cat} — launch Sandbox Engine to auto-populate all real models!"),
                            false,
                        ).with_preview_spec(PreviewSpec {
                            kind: PreviewKind::Vehicle,
                            title: (*name).to_owned(),
                            subtitle: format!("Class: {cat}"),
                            badge: cat_slug.to_ascii_uppercase(),
                            exact_slug: slugify(name),
                            hash_hex: String::new(),
                            category_slug: cat_slug.into(),
                        }));
                    }
                }
                if (show_all || cat_lbl == "Built-In Cheats") && !self.rvas.builtin_vehicles.is_empty() {
                    items.push(MenuItem::sep("---Built-In Cheat Vehicles---"));
                    for (idx, v) in self.rvas.builtin_vehicles.iter().enumerate() {
                        if !needle.is_empty()
                            && !v.name.to_ascii_lowercase().contains(&needle)
                            && !v.category.to_ascii_lowercase().contains(&needle)
                            && !format!("{:016x}", v.hash64).contains(&needle)
                        {
                            continue;
                        }
                        let cat_slug = vehicle_category_slug(&v.category, &v.name);
                        items.push(MenuItem::option(
                            &v.name,
                            Action::SpawnBuiltInVehicle(idx),
                            &format!("Auto-streams & spawns 0x{:016X} right in front of player", v.hash64),
                            true,
                        ).with_preview_spec(PreviewSpec {
                            kind: PreviewKind::Vehicle,
                            title: v.name.clone(),
                            subtitle: format!("Built-In Cheat  •  0x{:08X}", (v.hash64 >> 32) as u32),
                            badge: cat_slug.to_ascii_uppercase(),
                            exact_slug: slugify(&v.name),
                            hash_hex: format!("{:016x}", v.hash64),
                            category_slug: cat_slug.into(),
                        }));
                    }
                }
            }

            SubmenuId::VehicleCustoms => {
                let preview = Rgba::new(self.veh_custom_rgb[0], self.veh_custom_rgb[1], self.veh_custom_rgb[2], 255);
                let preview2 = Rgba::new(self.veh_sec_rgb[0], self.veh_sec_rgb[1], self.veh_sec_rgb[2], 255);
                let preview_neon = Rgba::new(self.veh_neon_rgb[0], self.veh_neon_rgb[1], self.veh_neon_rgb[2], 255);
                items.push(MenuItem::option("Max Upgrade & Repair (All)", Action::MaxUpgradeVehicle, "Applies Mod Kit, Subwoofer, Neon, 0% wash, full repair & 2.0x engine boost!", true));
                items.push(MenuItem::option("Fix & Wash Vehicle", Action::VehicleRepair, "Instantly repairs body, engine & washes dirt to 0%", true));
                items.push(MenuItem::submenu("Extras (1-13) & Per-Channel Neon", SubmenuId::VehicleExtras, "Toggle Vehicle Extras #1-#13, Subwoofer (bit 25) & L/R/F/B Neon Tubes!", true));
                items.push(MenuItem::submenu("Saved Vehicles", SubmenuId::SavedVehicles, "Save & load custom vehicle builds to menyooStuff/Vehicles/", true));
                items.push(MenuItem::option(&format!("Saved Build Plate Label: [{}]", self.veh_plate_text), Action::OpenTextPrompt(TextPromptKind::CustomPlate), "8-char label stored in Saved Vehicles JSON (cosmetic build tag; not live plate mesh text)!", true));
                items.push(MenuItem::toggle("Vehicle Invincibility", self.veh_invincible, Action::ToggleVehInvincible, "Native damage-proof God Mode for current/last vehicle", true));
                items.push(MenuItem::toggle("Rainbow Paint Mode", self.veh_rainbow, Action::ToggleVehRainbow, "Smooth 30 Hz HSV rainbow primary paint cycle!", true));
                items.push(MenuItem::sep("---Mods, Handling & Wash (LIVE)---"));
                items.push(MenuItem::slider("Mod Kit ID", format!("Kit #{}", self.veh_mod_kit), Action::AdjustVehModKit, "Applies CVehicleModComp::SetModKit + ApplyVariation (0 - 32) live!", true));
                items.push(MenuItem::slider("Livery / Trim Index", format!("Liv #{}", self.veh_livery), Action::AdjustVehLivery, "Native vehicle livery variation byte (0 - 31) live!", true));
                items.push(MenuItem::slider("Paint Gloss / Sheen", format!("{}%", (self.veh_gloss * 100.0).round() as u32), Action::AdjustVehGloss, "Native shader gloss & wet clearcoat finish (0% Dry - 100% Showroom)!", true));
                items.push(MenuItem::slider("Window / Clearcoat Tint", format!("{}%", (self.veh_tint_param * 100.0).round() as u32), Action::AdjustVehTintParam, "Native veh_set_shader_tint_param window & clearcoat tint (0% - 100%)!", true));
                items.push(MenuItem::slider("Vehicle Opacity (Alpha)", format!("{}", self.veh_alpha), Action::AdjustVehAlpha, "Live SetEntityAlpha on vehicle (0 Cloaked - 255 Solid)!", true));
                items.push(MenuItem::toggle("Bulletproof Tires", self.veh_bulletproof_tires, Action::ToggleVehBulletproofTires, "Native SET_VEHICLE_TYRES_CAN_BURST(false) on CVehicleWheelComp!", true));
                items.push(MenuItem::toggle("Drift / Low-Grip Tires", self.veh_drift_mode, Action::ToggleVehDriftMode, "Native SET_VEHICLE_REDUCE_GRIP(true) for effortless powerslides!", true));
                items.push(MenuItem::slider("Tire Grip Multiplier", format!("{:.2}x", self.veh_grip_mult), Action::AdjustVehGripMult, "1x restores original tracked values. Custom grip and Drift cannot overlap.", true));
                items.push(MenuItem::tag("Grip State", hook::grip_status(), "Tracked axle/engine baselines or native drift requests.", true));
                items.push(MenuItem::slider("Engine Power Multiplier", format!("{:.2}x", self.veh_power_mult), Action::AdjustVehPowerMult, "Acceleration & top-speed thrust boost (0.5x - 10.0x)", true));
                items.push(MenuItem::slider("Dirt / Mud Level", format!("{}%", (self.veh_dirt_level * 100.0).round() as u32), Action::AdjustVehDirtLevel, "LIVE vehicle dirt & mud shader intensity (0% Clean - 100% Swamp)", true));
                items.push(MenuItem::sep("---Underglow Neon Kit (LIVE)---"));
                items.push(MenuItem::toggle("Neon Lights (All 4 Sides)", self.veh_neon_enabled, Action::ToggleVehNeon, "LIVE toggles Left, Right, Front & Back neon underglow channels!", true));
                items.push(MenuItem::toggle("  Neon Tube: Left", self.veh_neon_channels[0], Action::ToggleVehNeonChannel(0), "Native veh_set_neon_channels Left tube toggle!", true));
                items.push(MenuItem::toggle("  Neon Tube: Right", self.veh_neon_channels[1], Action::ToggleVehNeonChannel(1), "Native veh_set_neon_channels Right tube toggle!", true));
                items.push(MenuItem::toggle("  Neon Tube: Front", self.veh_neon_channels[2], Action::ToggleVehNeonChannel(2), "Native veh_set_neon_channels Front tube toggle!", true));
                items.push(MenuItem::toggle("  Neon Tube: Back", self.veh_neon_channels[3], Action::ToggleVehNeonChannel(3), "Native veh_set_neon_channels Rear tube toggle!", true));
                items.push(MenuItem::toggle("Rainbow Underglow Neon", self.veh_rainbow_neon, Action::ToggleVehRainbowNeon, "LIVE 30 Hz HSV rainbow neon cycle across all 4 underglow tubes!", true));
                items.push(MenuItem::slider("Neon Red", format!("{}", self.veh_neon_rgb[0]), Action::AdjustVehNeonR, "Live vehicle underglow neon Red channel (0 - 255)", true).with_preview(preview_neon));
                items.push(MenuItem::slider("Neon Green", format!("{}", self.veh_neon_rgb[1]), Action::AdjustVehNeonG, "Live vehicle underglow neon Green channel (0 - 255)", true).with_preview(preview_neon));
                items.push(MenuItem::slider("Neon Blue", format!("{}", self.veh_neon_rgb[2]), Action::AdjustVehNeonB, "Live vehicle underglow neon Blue channel (0 - 255)", true).with_preview(preview_neon));
                items.push(MenuItem::sep("---Primary Paint RGB (LIVE)---"));
                items.push(MenuItem::slider("Primary Red", format!("{}", self.veh_custom_rgb[0]), Action::AdjustVehCustomR, "Live vehicle primary paint Red channel (0 - 255)", true).with_preview(preview));
                items.push(MenuItem::slider("Primary Green", format!("{}", self.veh_custom_rgb[1]), Action::AdjustVehCustomG, "Live vehicle primary paint Green channel (0 - 255)", true).with_preview(preview));
                items.push(MenuItem::slider("Primary Blue", format!("{}", self.veh_custom_rgb[2]), Action::AdjustVehCustomB, "Live vehicle primary paint Blue channel (0 - 255)", true).with_preview(preview));
                items.push(MenuItem::sep("---Secondary Paint RGB (LIVE)---"));
                items.push(MenuItem::slider("Secondary Red", format!("{}", self.veh_sec_rgb[0]), Action::AdjustVehSecR, "Live vehicle secondary paint Red channel (0 - 255)", true).with_preview(preview2));
                items.push(MenuItem::slider("Secondary Green", format!("{}", self.veh_sec_rgb[1]), Action::AdjustVehSecG, "Live vehicle secondary paint Green channel (0 - 255)", true).with_preview(preview2));
                items.push(MenuItem::slider("Secondary Blue", format!("{}", self.veh_sec_rgb[2]), Action::AdjustVehSecB, "Live vehicle secondary paint Blue channel (0 - 255)", true).with_preview(preview2));
                items.push(MenuItem::sep("---Neon Colour Presets---"));
                for (idx, (name, rgb)) in PRESET_COLOURS.iter().enumerate() {
                    let matched = self.veh_neon_enabled && self.veh_neon_rgb == *rgb;
                    items.push(MenuItem::tick(
                        &format!("Neon: {name}"),
                        matched,
                        Action::ApplyVehNeonPreset(idx),
                        "Enable underglow neon & apply preset colour live",
                        true,
                    ).with_preview(Rgba::new(rgb[0], rgb[1], rgb[2], 255)));
                }
                items.push(MenuItem::sep("---Primary Paint Presets---"));
                for (idx, (name, rgb)) in PRESET_COLOURS.iter().enumerate() {
                    let matched = !self.veh_rainbow && self.veh_custom_rgb == *rgb;
                    items.push(MenuItem::tick(
                        name,
                        matched,
                        Action::ApplyVehPaintPreset(idx),
                        "Apply custom Primary RGB paint live to vehicle shader",
                        true,
                    ).with_preview(Rgba::new(rgb[0], rgb[1], rgb[2], 255)));
                }
                items.push(MenuItem::sep("---Secondary Paint Presets---"));
                for (idx, (name, rgb)) in PRESET_COLOURS.iter().enumerate() {
                    let matched = self.veh_sec_rgb == *rgb;
                    items.push(MenuItem::tick(
                        &format!("2nd: {name}"),
                        matched,
                        Action::ApplyVehSecPreset(idx),
                        "Apply custom Secondary RGB paint live to vehicle shader",
                        true,
                    ).with_preview(Rgba::new(rgb[0], rgb[1], rgb[2], 255)));
                }
            }

            SubmenuId::VehicleExtras => {
                let sub_on = (self.veh_mod_bits_mask & (1u64 << 25)) != 0;
                items.push(MenuItem::sep("---Per-Channel Underglow Neon---"));
                items.push(MenuItem::toggle("Neon Left Channel", self.veh_neon_channels[0], Action::ToggleVehNeonChannel(0), "Native veh_set_neon_channels Left tube toggle!", true));
                items.push(MenuItem::toggle("Neon Right Channel", self.veh_neon_channels[1], Action::ToggleVehNeonChannel(1), "Native veh_set_neon_channels Right tube toggle!", true));
                items.push(MenuItem::toggle("Neon Front Channel", self.veh_neon_channels[2], Action::ToggleVehNeonChannel(2), "Native veh_set_neon_channels Front tube toggle!", true));
                items.push(MenuItem::toggle("Neon Back Channel", self.veh_neon_channels[3], Action::ToggleVehNeonChannel(3), "Native veh_set_neon_channels Rear tube toggle!", true));
                items.push(MenuItem::sep("---Audio & Roof / Trim Extras---"));
                items.push(MenuItem::toggle("Subwoofer System (Mod 25)", sub_on, Action::ToggleVehModBit(25), "Native eVehicleModType::Subwoofer (bit 25) toggle!", true));
                for extra_id in 1..=13u32 {
                    let on = (self.veh_extras_mask & (1u32 << extra_id)) != 0;
                    items.push(MenuItem::toggle(
                        &format!("Vehicle Extra #{extra_id}"),
                        on,
                        Action::ToggleVehExtra(extra_id),
                        "Native symmetrical Vehicle Extra setter/clearer (rollbar, roof, luggage, lightbar)!",
                        true,
                    ));
                }
            }

            SubmenuId::VehicleDoors => {
                items.push(MenuItem::option("Open All Doors", Action::VehicleDoorsAll(0), "Swings open all doors, hood & trunk live!", true));
                items.push(MenuItem::option("Shut All Doors", Action::VehicleDoorsAll(1), "Closes all doors, hood & trunk cleanly!", true));
                items.push(MenuItem::option("Pop / Detach All Doors", Action::VehicleDoorsAll(2), "Detaches all doors from vehicle hinges!", true));
                items.push(MenuItem::option("Latch Open Hood / Roof", Action::VehicleDoorLatch(4, true), "Native veh_set_door_control latch open on hood/convertible slot!", true));
                items.push(MenuItem::option("Latch Open Trunk / Tailgate", Action::VehicleDoorLatch(5, true), "Native veh_set_door_control latch open on trunk slot!", true));
                items.push(MenuItem::sep("---Individual Doors---"));
                const DOOR_NAMES: &[&str] = &[
                    "Front Left (Driver)",
                    "Front Right (Passenger)",
                    "Rear Left",
                    "Rear Right",
                    "Hood / Bonnet",
                    "Trunk / Boot",
                ];
                for (idx, name) in DOOR_NAMES.iter().enumerate() {
                    items.push(MenuItem::option(
                        &format!("Open {name}"),
                        Action::VehicleDoorSingle(0, idx as i32),
                        "Opens this specific door via native veh_door_open",
                        true,
                    ));
                    items.push(MenuItem::option(
                        &format!("Shut {name}"),
                        Action::VehicleDoorSingle(1, idx as i32),
                        "Shuts this specific door via native veh_door_shut",
                        true,
                    ));
                }
            }

            SubmenuId::SavedVehicles => {
                items.push(MenuItem::option("Save Current Vehicle Build...", Action::OpenTextPrompt(TextPromptKind::SaveCustomVehicle), "Saves the verified current vehicle model and current menu settings; not a full live customization snapshot.", true));
                items.push(MenuItem::tag("Saved Build State", hook::saved_vehicle_status(), "Verified spawn and per-field results: verified readback, issued native calls, skipped/failed operations.", true));
                items.push(MenuItem::option("Release Saved Vehicle Effects", Action::ReleaseSavedVehicleEffects, "Releases scoped God Mode, Power and Fuel Burn Rate; restores tracked baselines during gameplay.", true));
                items.push(MenuItem::sep(&format!("---Saved Rides ({})---", self.saved_vehicles.len())));
                if self.saved_vehicles.is_empty() {
                    items.push(MenuItem::tag("No Saved Rides Yet", "Empty".into(), "Use 'Save Current Vehicle Build...' above to persist your ride!", true));
                } else {
                    for (idx, name) in self.saved_vehicles.iter().enumerate() {
                        let cat_slug = vehicle_category_slug("Cars", name);
                        items.push(MenuItem::option(
                            name,
                            Action::LoadSavedVehicle(idx),
                            "Spawns the model first, then applies saved fields only to its verified identity. Runtime effects remain scoped to that vehicle.",
                            true,
                        ).with_preview_spec(PreviewSpec {
                            kind: PreviewKind::Vehicle,
                            title: name.clone(),
                            subtitle: "Saved Apex Customs Build".into(),
                            badge: "SAVED".into(),
                            exact_slug: slugify(name),
                            hash_hex: String::new(),
                            category_slug: cat_slug.into(),
                        }));
                    }
                }
            }

            SubmenuId::TeleportOptions => {
                items.push(MenuItem::option("Forward", Action::TeleportForward, "Verified 5m warp along the current ped/vehicle's horizontal heading; preserves vehicle height", true));
                let wp_desc = match self.world.waypoint_xyz {
                    Some([x, y, _]) => format!("Teleport to active waypoint ({x:.0}, {y:.0}) with simulation-thread position verification"),
                    None => "LIVE Teleport to active Metro map waypoint (or GPS objective)".into(),
                };
                items.push(MenuItem::option("Waypoint", Action::TeleportWaypoint, &wp_desc, true));
                items.push(MenuItem::option("Drop Waypoint Ahead (+120m)", Action::SetWaypointAhead, "Plots a live map & GPS waypoint 120m ahead of your heading via native set_new_waypoint!", true));
                items.push(MenuItem::option("Drop Waypoint: Oceanfront Beach", Action::SetWaypointPreset(4), "Plots a live GPS route to Oceanfront Beach on the map & radar!", true));
                items.push(MenuItem::option("Clear Active Waypoint", Action::ClearWaypoint, "Clears the active map & GPS waypoint via native set_waypoint_off!", true));
                items.push(MenuItem::option("Into Nearest Vehicle", Action::TeleportNearestVehicle, "Finds closest live CVehicle* and warps you straight into the driver's seat!", true));
                items.push(MenuItem::toggle("Display Coords (XYZH)", self.cfg.display_xyzh, Action::ToggleDisplayXyzh, "Show live X / Y / Z / Heading HUD in top-right", true));
                items.push(MenuItem::sep("---Ready To Go---"));
                items.push(MenuItem::submenu("Metro Landmarks (31 Spots)", SubmenuId::TeleportMetro, "31 Sandbox Engine Metro landmarks: Oceanfront Beach, Coastal Harbor, Little Cuba, Prison, Clubs & North Ridge!", true));
                items.push(MenuItem::sep("---Custom---"));
                items.push(MenuItem::submenu("Custom Coordinates", SubmenuId::TeleportCustomCoords, "Dial exact X / Y / Z world coordinates", true));
                items.push(MenuItem::submenu("Favourites", SubmenuId::TeleportFavourites, "Save and recall custom locations", true));
            }

            SubmenuId::TeleportMetro => {
                for (idx, (name, c)) in METRO_LOCATIONS.iter().enumerate() {
                    items.push(MenuItem::option(
                        name,
                        Action::TeleportPreset(idx),
                        &format!("LIVE Warp -> XYZ: {:.1}, {:.1}, {:.1}", c[0], c[1], c[2]),
                        true,
                    ));
                }
            }

            SubmenuId::TeleportCustomCoords => {
                items.push(MenuItem::option("Grab Live Player XYZ", Action::GrabLiveCoords, "Copy live CPed X/Y/Z into sliders via rvas.json", true));
                items.push(MenuItem::option("Input X, Y, Z...", Action::OpenTextPrompt(TextPromptKind::CustomCoords), "Type exact coordinates directly (e.g. 1420, -1840, 12.5)", true));
                items.push(MenuItem::slider("  X", format!("{:.1}", self.custom_coords[0]), Action::AdjustCoordX, "Adjust X coordinate (+/- 10m)", true));
                items.push(MenuItem::slider("  Y", format!("{:.1}", self.custom_coords[1]), Action::AdjustCoordY, "Adjust Y coordinate (+/- 10m)", true));
                items.push(MenuItem::slider("  Z", format!("{:.1}", self.custom_coords[2]), Action::AdjustCoordZ, "Adjust Z altitude (+/- 5m)", true));
                items.push(MenuItem::option("Apply Teleport", Action::ApplyCustomCoords, "Warps cleanly via CEntity::SetMatrix + UpdateWorldPosition (no snap-back)", true));
                items.push(MenuItem::option("Save To Favourites...", Action::OpenTextPrompt(TextPromptKind::FavouriteName), "Type custom name and persist to menyooStuff/Favourites.ini", true));
            }

            SubmenuId::TeleportFavourites => {
                items.push(MenuItem::option("Save Named Spot...", Action::OpenTextPrompt(TextPromptKind::FavouriteName), "Type custom bookmark name for current XYZ", true));
                items.push(MenuItem::option("Quick Save Current XYZ", Action::SaveFavouriteCoord, "Quickly add current coordinates to Favourites.ini", true));
                items.push(MenuItem::sep("---Saved Locations---"));
                for (idx, fav) in self.favourite_coords.iter().enumerate() {
                    items.push(MenuItem::option(
                        &fav.name,
                        Action::ApplyFavouriteCoord(idx),
                        &format!("LIVE Warp -> XYZ: {:.1}, {:.1}, {:.1}", fav.coords[0], fav.coords[1], fav.coords[2]),
                        true,
                    ));
                }
            }

            SubmenuId::WeaponOptions => {
                items.push(MenuItem::sep("---Trigger & Reticle---"));
                if !proxy {
                    items.push(MenuItem::toggle("Rapid-Fire Trigger", self.rapid_fire, Action::ToggleRapidFire, "Pulses RT automatically while firing", true));
                    items.push(MenuItem::slider("Rapid-Fire Rate", format!("{} Hz", self.rapid_fire_hz), Action::AdjustRapidFireHz, "Trigger pulse rate (4 - 25 Hz)", true));
                }
                items.push(MenuItem::slider("Custom Reticle", CROSSHAIR_STYLES[self.cfg.crosshair_style].into(), Action::CycleCrosshair, "On-screen custom crosshair overlay", true));
                items.push(MenuItem::sep("---Live Ammo & Melee Hax---"));
                items.push(MenuItem::toggle("Explosive Ammo", self.wep_explosive, Action::ToggleExplosiveBullets, "LIVE native PLAYER_RESET_FLAG_EXPLOSIVE_AMMO_ON every frame!", true));
                items.push(MenuItem::toggle("Fire Ammo", self.wep_fire, Action::ToggleFireAmmo, "LIVE native PLAYER_RESET_FLAG_FIRE_AMMO_ON every frame!", true));
                items.push(MenuItem::toggle("Explosive Melee", self.wep_explosive_melee, Action::ToggleExplosiveMelee, "LIVE native PLAYER_RESET_FLAG_EXPLOSIVE_MELEE_ON every frame!", true));
                items.push(MenuItem::sep("---Arsenal (Physical Inventory Slots)---"));
                items.push(MenuItem::option(
                    "Give Balanced Wheel Loadout",
                    Action::GiveTacticalLoadout,
                    "Grants & equips 12 balanced weapons across Pistols, SMGs, Rifles, Shotguns, Heavy & Melee!",
                    true,
                ).with_preview_spec(PreviewSpec {
                    kind: PreviewKind::Weapon,
                    title: "Balanced Tactical Loadout".into(),
                    subtitle: "12 Multi-Class Firearms + Max Reserve Ammo".into(),
                    badge: "LOADOUT".into(),
                    exact_slug: "balanced_loadout".into(),
                    hash_hex: String::new(),
                    category_slug: "rifles".into(),
                }));
                items.push(MenuItem::option("Refill All Ammo", Action::RefillAllAmmo, "Tops up active clip & carried reserve ammo via secondary ammo inventory!", true));
                items.push(MenuItem::option("Remove All Weapons", Action::RemoveAllWeapons, "LIVE SwissTable weapon removal clearing carried weapons from CPedInventory!", true));
                items.push(MenuItem::sep("---Weapon Maintenance & Wear---"));
                items.push(MenuItem::submenu(
                    &format!("Weapon Attachments & Optics ({})", self.live_attachments.len()),
                    SubmenuId::WeaponAttachments,
                    "Scan & equip live Sandbox Engine Weapon Attachments, Scopes, Suppressors & Grips!",
                    true,
                ));
                items.push(MenuItem::toggle("No Weapon Degradation", self.wep_no_degradation, Action::ToggleNoWepDegradation, "Tracks original PCF 294 and degradation bit on verified carried weapons; cleaning remains irreversible.", true));
                items.push(MenuItem::option("Clean Active Weapon (0% Wear)", Action::CleanActiveWeapon, "Zeroes active weapon degradation float & clears rust/mud/soot bits!", true));
                items.push(MenuItem::slider("Weapon Soot Wear", format!("{}%", (self.wep_soot * 100.0).round() as u32), Action::AdjustWeaponSoot, "Live CWeaponComponentDegradation Soot channel (0% - 100%)!", true));
                items.push(MenuItem::slider("Weapon Dirt / Mud Wear", format!("{}%", (self.wep_dirt * 100.0).round() as u32), Action::AdjustWeaponDirt, "Live CWeaponComponentDegradation Dirt/Mud channel (0% - 100%)!", true));
                items.push(MenuItem::slider("Weapon Rust Wear", format!("{}%", (self.wep_rust * 100.0).round() as u32), Action::AdjustWeaponRust, "Live CWeaponComponentDegradation Rust channel (0% - 100%)!", true));
                items.push(MenuItem::toggle("Weapon Flashlight / Laser", self.wep_flashlight, Action::ToggleWeaponFlashlight, "Native CWeaponComponentFlashlight toggle on active firearm!", true));
                items.push(MenuItem::toggle("Fast / Unpenalized Reloads", self.wep_fast_reload, Action::ToggleFastReloadFlag, "Sets PCF_DisableReloadMultiplier (424) removing sluggish reload penalties!", true));
                items.push(MenuItem::option("Cycle Active Ammo Variant", Action::CycleWeaponAmmoType, "Auto-grants & switches weapon ammo (Standard / Express / HP / AP)!", true));
                items.push(MenuItem::slider(
                    "Explosion Type (69-Tag Engine)",
                    EXPLOSION_TAGS[self.explosion_tag_idx % EXPLOSION_TAGS.len()].1.into(),
                    Action::CycleExplosionTag,
                    "Select Lightning Strike, Firework, Water Hydrant, Molotov, Gas, Dynamite & more for Fun/Veh Guns!",
                    true,
                ));
                items.push(MenuItem::toggle("Soft-Lock Aimbot (RMB+LMB / LT+RT)", self.wep_aimbot, Action::ToggleAimbot, "Crosshair aim assist: hold Aim + Fire (KB+M or Controller) for lethal strike on aimed ped!", true));
                items.push(MenuItem::toggle("Triggerbot (Auto-Fire on RMB / LT)", self.wep_triggerbot, Action::ToggleTriggerbot, "Automatically fires lethal hit when aiming crosshair (RMB or LT) over any hostile NPC!", true));
                items.push(MenuItem::toggle("Tranquilizer / Knockout Rounds", self.wep_tranq_rounds, Action::ToggleTranqRounds, "Non-lethal LMB / RT rounds knock down & surrender aimed NPCs without killing!", true));
                items.push(MenuItem::slider("Fun Gun Mode (18 Guns)", FUN_GUN_MODES[self.fun_gun_mode % FUN_GUN_MODES.len()].into(), Action::CycleFunGunMode, "18 Fun Guns (LMB or Gamepad RT): Teleport, Gravity, Airstrike, Soul-Switch, Revive, Rope & Paintball!", true));
                items.push(MenuItem::toggle("Infinite Ammo", self.wep_inf_ammo, Action::ToggleInfAmmo, "Tracks ammo flags on manager-resolved weapons; restores known original bits on release.", true));
                items.push(MenuItem::toggle("No Reload", self.wep_no_reload, Action::ToggleNoReload, "Tracks original ammo-component bit and refills a validated current clip.", true));
                items.push(MenuItem::tag("Armory State", hook::armory_status(), "Tracks ammo/wear records and reports unavailable components; native inventory flags have no verified getters.", true));
                items.push(MenuItem::toggle("One-Hit Kill", self.wep_one_hit, Action::ToggleOneHitKill, "LIVE 100.0x player weapon damage multiplier on CPed combat comp!", true));
                items.push(MenuItem::slider("Damage Multiplier", format!("{:.1}x", self.wep_damage_mult), Action::AdjustWeaponDamage, "1x releases the override and restores captured combat-component values; One-Hit Kill takes priority.", true));
                items.push(MenuItem::tag("Damage State", hook::damage_status(), "Tracks original damage values and readback errors, not actual combat effectiveness.", true));
                let scan_w_lbl = if self.live_weapons.is_empty() {
                    "Scan Live Sandbox Engine Weapon Table".into()
                } else {
                    format!("Rescan Live Weapons ({} Found)", self.live_weapons.len())
                };
                items.push(MenuItem::option(&scan_w_lbl, Action::ScanLiveWeapons, "Walks g_WeaponInfoTable & g_ItemInfoTable in RAM to list ALL weapons", true));
                let wcat_lbl = WEAPON_CATEGORIES[self.wep_category_idx % WEAPON_CATEGORIES.len()];
                items.push(MenuItem::slider("Weapon Category", wcat_lbl.into(), Action::CycleWeaponCategory, "Filter arsenal by Pistols, SMGs, Rifles, Shotguns, Heavy or Melee", true));
                let wsearch_lbl = if self.weapon_search.is_empty() {
                    "Search Weapons...".into()
                } else {
                    format!("Search: \"{}\"", self.weapon_search)
                };
                items.push(MenuItem::option(&wsearch_lbl, Action::OpenTextPrompt(TextPromptKind::WeaponSearch), "Type to filter all discovered Sandbox Engine weapons by name or hash", true));
                if !self.weapon_search.is_empty() {
                    items.push(MenuItem::option("Clear Weapon Search", Action::ClearWeaponSearch, "Show full uncapped weapon catalog", true));
                }
                if !self.live_weapons.is_empty() {
                    let needle = self.weapon_search.to_ascii_lowercase();
                    let show_all = self.wep_category_idx == 0;
                    items.push(MenuItem::sep(&format!("---All Discovered Weapons ({})---", self.live_weapons.len())));
                    for (idx, w) in self.live_weapons.iter().enumerate() {
                        if !show_all && w.category != wcat_lbl {
                            continue;
                        }
                        if !needle.is_empty()
                            && !w.name.to_ascii_lowercase().contains(&needle)
                            && !w.category.to_ascii_lowercase().contains(&needle)
                            && !format!("{:08x}", w.hash32).contains(&needle)
                        {
                            continue;
                        }
                        let w_slug = weapon_category_slug(&w.category);
                        items.push(MenuItem::option(
                            &w.name,
                            Action::GiveLiveWeapon(idx),
                            &format!("Give & equip [{}] 0x{:08X} (ammo_types={}) via CPedInventory", w.category, w.hash32, w.ammo_types),
                            true,
                        ).with_preview_spec(PreviewSpec {
                            kind: PreviewKind::Weapon,
                            title: w.name.clone(),
                            subtitle: format!("{}  •  0x{:08X}", w.category, w.hash32),
                            badge: w_slug.to_ascii_uppercase(),
                            exact_slug: slugify(&w.name),
                            hash_hex: format!("{:08x}", w.hash32),
                            category_slug: w_slug.into(),
                        }));
                    }
                }
            }

            SubmenuId::WeaponAttachments => {
                items.push(MenuItem::toggle("Weapon Flashlight / Laser", self.wep_flashlight, Action::ToggleWeaponFlashlight, "Native CWeaponComponentFlashlight toggle on active firearm!", true));
                let scan_lbl = if self.live_attachments.is_empty() {
                    "Scan Live Weapon Attachments (RAM)".into()
                } else {
                    format!("Rescan Live Attachments ({} Found)", self.live_attachments.len())
                };
                items.push(MenuItem::option(&scan_lbl, Action::ScanLiveAttachments, "Scans g_WeaponComponentInfoTable (3D physical parts) + CInventoryItemCatalog!", true));
                if self.last_equipped_att_hash != 0 {
                    items.push(MenuItem::option(
                        &format!("Remove Last 3D Component (0x{:08X})", self.last_equipped_att_hash),
                        Action::RemoveLiveAttachment(usize::MAX),
                        "Detaches the last mounted physical 3D weapon component live via wep_comp_list_remove + wep_comp_apply!",
                        true,
                    ));
                }
                items.push(MenuItem::sep(&format!("---Discovered Attachments ({})---", self.live_attachments.len())));
                if self.live_attachments.is_empty() {
                    items.push(MenuItem::tag("No Attachments Scanned Yet", "Scan Above".into(), "Press Select on 'Scan Live Weapon Attachments' while in Story Mode!", true));
                } else {
                    for (idx, att) in self.live_attachments.iter().enumerate() {
                        let tag = if att.is_physical_comp { "3D" } else { "Mod" };
                        items.push(MenuItem::option(
                            &format!("{} [{} | {}]", att.name, tag, att.slot_kind),
                            Action::EquipLiveAttachment(idx),
                            &format!("Mount 0x{:08X} ({}) live on active firearm!", att.item_hash32, if att.is_physical_comp { "3D physical component" } else { "catalog attachment" }),
                            true,
                        ));
                    }
                }
            }

            SubmenuId::WeatherLighting => {
                items.push(MenuItem::sep("---Direct Engine Weather (LIVE)---"));
                let w_cur = self.world.weather_prev.map_or_else(
                    || "--".into(),
                    |id| {
                        self.live_weathers
                            .iter()
                            .find(|w| w.id == id)
                            .map_or_else(|| format!("#{id}"), |w| w.name.clone())
                    },
                );
                let sel_name = self
                    .live_weathers
                    .iter()
                    .find(|w| w.id == self.engine_weather_id)
                    .map_or_else(|| format!("#{}", self.engine_weather_id), |w| w.name.clone());
                items.push(MenuItem::slider("Engine Weather", format!("{sel_name} ({w_cur})"), Action::AdjustEngineWeatherId, "Select any discovered live Sandbox Engine weather type from g_Weather!", true));
                items.push(MenuItem::toggle("Lock Engine Weather", self.engine_weather_locked, Action::ToggleEngineWeatherLock, "Sets g_Weather force-lock byte to freeze transitions", true));
                items.push(MenuItem::option("Set Weather Now", Action::ApplyEngineWeatherNow, "Applies selected weather & lock via main-thread ForceWeather", true));
                items.push(MenuItem::option("Cycle Weather", Action::CycleEngineWeatherLive, "Triggers built-in Cheat #6 weather cycle on main thread", true));
                items.push(MenuItem::slider("Weather / Wind Intensity", format!("{:.2}x", self.weather_intensity), Action::AdjustWeatherIntensity, "Native weather_set_intensity + world_set_wind_or_scale (0.00 Calm - 2.00 Hurricane)!", true));
                items.push(MenuItem::toggle("Native Engine Night Vision FX", self.native_nightvision, Action::ToggleNativeNightVision, "Native Sandbox Engine engine gfx_set_nightvision_fx hardware night-vision toggle!", true));
                items.push(MenuItem::toggle("Native Engine Thermal FX", self.native_thermalvision, Action::ToggleNativeThermalVision, "Native Sandbox Engine engine gfx_set_thermal_fx hardware FLIR heat-vision toggle!", true));
                items.push(MenuItem::option("Launch Firework Show! (6 Bursts)", Action::LaunchFireworkShow, "Fires a celebratory 6-burst EXP_TAG_FIREWORK (21) show into the Vice sky!", true));
                items.push(MenuItem::option(
                    &format!("Rescan Live Weathers ({} Found)", self.live_weathers.len()),
                    Action::ScanLiveWeathers,
                    "Reads all CWeatherTypeFromXmlFile names dynamically from g_Weather RAM!",
                    true,
                ));
                if !self.live_weathers.is_empty() {
                    items.push(MenuItem::sep("---Live Sandbox Engine Weathers---"));
                    for (idx, w) in self.live_weathers.iter().enumerate() {
                        let active = self.world.weather_prev == Some(w.id);
                        let w_slug = weather_category_slug(&w.name);
                        items.push(MenuItem::tick(
                            &w.name,
                            active,
                            Action::ApplyLiveWeather(idx),
                            &format!("LIVE ForceWeather #{} ({}) on main simulation thread", w.id, w.short_name),
                            true,
                        ).with_preview_spec(PreviewSpec {
                            kind: PreviewKind::Weather,
                            title: w.name.clone(),
                            subtitle: format!("Weather ID #{}  •  {}", w.id, w.short_name),
                            badge: w_slug.to_ascii_uppercase(),
                            exact_slug: slugify(&w.name),
                            hash_hex: String::new(),
                            category_slug: w_slug.into(),
                        }));
                    }
                }
                if !proxy {
                    items.push(MenuItem::sep("---Mood Presets---"));
                    for (idx, p) in LIGHTING_PRESETS.iter().enumerate() {
                        let w_slug = weather_category_slug(p.name);
                        items.push(MenuItem::tick(
                            p.name,
                            self.active_lighting_preset == Some(idx) && !self.emp_blackout,
                            Action::ApplyLightingPreset(idx),
                            p.desc,
                            true,
                        ).with_preview_spec(PreviewSpec {
                            kind: PreviewKind::Weather,
                            title: p.name.to_owned(),
                            subtitle: p.desc.to_owned(),
                            badge: "LIGHTING".into(),
                            exact_slug: slugify(p.name),
                            hash_hex: String::new(),
                            category_slug: w_slug.into(),
                        }));
                    }
                    items.push(MenuItem::sep("---Ambient GI & SSAO---"));
                    items.push(MenuItem::slider("Ambient Brightness", format!("{:.2}", self.ambient_level), Action::AdjustAmbientLevel, "Indirect diffuse bounce brightness", true));
                    items.push(MenuItem::submenu("Ambient Sky Tint", SubmenuId::WeatherTint, "R/G/B sky light colour with swatch preview", true)
                        .with_preview(Rgba::new(self.ambient_tint[0], self.ambient_tint[1], self.ambient_tint[2], 255)));
                    items.push(MenuItem::slider("SSAO Strength", format!("{:.2}", self.ssao_strength), Action::AdjustSsaoStrength, "Screen-space crease shadow intensity", true));
                    items.push(MenuItem::slider("SSAO Radius", format!("{:.2} m", self.ssao_radius), Action::AdjustSsaoRadius, "World-space ambient occlusion radius", true));
                    items.push(MenuItem::toggle("Hemisphere Bounce", self.ambient_hemi, Action::ToggleAmbientHemi, "View-normal sky/ground lighting modulation", true));
                    items.push(MenuItem::toggle("EMP / Blackout", self.emp_blackout, Action::ToggleEmpBlackout, "Drops indirect GI light to pitch-black 0.00", true));
                    items.push(MenuItem::option("Reset Lighting", Action::ResetLighting, "Restore Run12 balanced cinematic lighting", true));
                }
            }

            SubmenuId::WeatherTint => {
                let preview = Rgba::new(self.ambient_tint[0], self.ambient_tint[1], self.ambient_tint[2], 255);
                items.push(MenuItem::slider("Red", format!("{}", self.ambient_tint[0]), Action::AdjustAmbientR, "Ambient red channel (0 - 255)", true).with_preview(preview));
                items.push(MenuItem::slider("Green", format!("{}", self.ambient_tint[1]), Action::AdjustAmbientG, "Ambient green channel (0 - 255)", true).with_preview(preview));
                items.push(MenuItem::slider("Blue", format!("{}", self.ambient_tint[2]), Action::AdjustAmbientB, "Ambient blue channel (0 - 255)", true).with_preview(preview));
                items.push(MenuItem::sep("---Presets---"));
                for (idx, (name, rgb)) in PRESET_COLOURS.iter().enumerate() {
                    let active = self.ambient_tint == *rgb;
                    items.push(MenuItem::tick(
                        name,
                        active,
                        Action::ApplyAmbientTintPreset(idx),
                        "Apply sky bounce colour tint",
                        true,
                    ).with_preview(Rgba::new(rgb[0], rgb[1], rgb[2], 255)));
                }
            }

            SubmenuId::TimeOptions => {
                const DAY_SPEEDS: &[&str] = &["Normal (5s/min)", "Slow (15s/min)", "Real-Time (1:1)", "Fast (1s/min)", "Timelapse (150ms/min)"];
                items.push(MenuItem::sep("---World Clock---"));
                items.push(MenuItem::slider("Hour", format!("{:02}", self.time_hour), Action::AdjustTimeHour, "Sets live Sandbox Engine world hour (00 - 23) via CClock::SetTime", true));
                items.push(MenuItem::slider("Minute", format!("{:02}", self.time_minute), Action::AdjustTimeMinute, "Sets live Sandbox Engine world minute (00 - 59) via CClock::SetTime", true));
                items.push(MenuItem::toggle("Pause Clock", self.time_paused, Action::TogglePauseClock, "Freezes/resumes Sandbox Engine sun & world clock via CClock::ms_isPausedForced", true));
                items.push(MenuItem::toggle("Sync With System", self.time_sync_system, Action::ToggleSyncClock, "Syncs Sandbox Engine world sky & clock to your Windows local time", true));
                items.push(MenuItem::slider("Day Cycle Speed", DAY_SPEEDS[self.clock_speed_idx % DAY_SPEEDS.len()].into(), Action::CycleDayCycleSpeed, "Adjusts CClock ms-per-game-minute speed", true));
                items.push(MenuItem::option("Dawn (06:00)", Action::ApplyTimePreset(6, 0), "Set world clock to Metro sunrise", true));
                items.push(MenuItem::option("Noon (12:00)", Action::ApplyTimePreset(12, 0), "Set world clock to high noon", true));
                items.push(MenuItem::option("Vice Sunset (18:45)", Action::ApplyTimePreset(18, 45), "Set world clock to golden Metro City sunset", true));
                items.push(MenuItem::option("Midnight (00:00)", Action::ApplyTimePreset(0, 0), "Set world clock to neon midnight", true));
                if !proxy {
                    items.push(MenuItem::sep("---Game Speed---"));
                    items.push(MenuItem::slider("Game Speed", format!("{:.2}x", self.timescale), Action::AdjustGameSpeed, "Monotonic QueryPerformanceCounter timescale (0.15x - 3.00x)", true));
                    items.push(MenuItem::toggle("Bullet Time On Aim", self.bullet_time_on_aim, Action::ToggleBulletTimeOnAim, "Slows game speed automatically while holding LT / Right-Click", true));
                    items.push(MenuItem::slider("Bullet Time Scale", format!("{:.2}x", self.bullet_time_scale), Action::AdjustBulletTimeScale, "Target timescale while aiming (0.15x - 0.75x)", true));
                    items.push(MenuItem::option("Reset Game Speed", Action::ResetGameSpeed, "Restore normal 1.00x real-time speed", true));
                }
                items.push(MenuItem::sep("---Clock HUD---"));
                items.push(MenuItem::toggle("Display Clock", self.cfg.display_clock, Action::ToggleDisplayClock, "Digital clock in top-right", true));
                items.push(MenuItem::toggle("24-Hour Format", self.cfg.clock_24h, Action::ToggleClock24h, "Switch between 24h and AM/PM clock display", true));
            }

            SubmenuId::ObjectSpooner => {
                let hud = hook::spooner_hud_snapshot();
                let att = hook::spooner_attach_offset();
                let att_rot = hook::spooner_attach_rot();
                let att_tgt = hook::spooner_attach_target() as usize;
                items.push(MenuItem::toggle("Spooner Mode", self.spooner_mode, Action::ToggleSpoonerMode, "LIVE prop builder HUD + IJKL/UO/NM/Del movement controls when menu closed!", true));
                items.push(MenuItem::toggle("Spooner Free-Cam Fly", self.freecam_enabled, Action::ToggleFreeCam, "Fly freely around Metro while placing & editing Spooner builds!", true));
                items.push(MenuItem::submenu(
                    &format!("Entity Database ({} Tracked)", hud.total_count),
                    SubmenuId::SpoonerDatabase,
                    "Manage every spawned/grabbed Prop, Vehicle & Ped: Teleport, Bring, AI Task & Edit!",
                    true,
                ));
                items.push(MenuItem::submenu("Saved Spooner Scenes", SubmenuId::SpoonerScenes, "Save & load full Object Spooner maps from menyooStuff/Spooner/*.json!", true));
                items.push(MenuItem::submenu("Spooner Settings", SubmenuId::SpoonerSettings, "Configure dynamic physics, invincibility & HUD readout", true));
                let scan_p_lbl = if self.live_props.is_empty() {
                    "Scan Live Sandbox Engine Prop Table".into()
                } else {
                    format!("Rescan Live Props ({} Found)", self.live_props.len())
                };
                items.push(MenuItem::option(&scan_p_lbl, Action::ScanLiveProps, "Walks g_ModelInfoHashTable for real MI_TYPE_BASE Sandbox Engine props!", true));
                let psearch_lbl = if self.prop_search.is_empty() {
                    "Search Props...".into()
                } else {
                    format!("Search: \"{}\"", self.prop_search)
                };
                items.push(MenuItem::option(&psearch_lbl, Action::OpenTextPrompt(TextPromptKind::PropSearch), "Type to filter all discovered Sandbox Engine props by name or hash", true));
                if !self.prop_search.is_empty() {
                    items.push(MenuItem::option("Clear Prop Search", Action::ClearPropSearch, "Show full uncapped prop catalog", true));
                }
                items.push(MenuItem::option("Input Prop Hash64...", Action::OpenTextPrompt(TextPromptKind::SpoonerPropHash64), "Type any 64-bit prop model hash to auto-stream & spawn ahead", true));
                items.push(MenuItem::option("Grab Aimed Entity (Crosshair Ray)", Action::SpoonerGrabAimed, "Picks the exact Prop, Vehicle or Ped under your 3D camera crosshair!", true));
                items.push(MenuItem::option("Grab Nearest World Prop", Action::SpoonerGrabNearest, "Selects the closest live CObject* in front of you from g_ObjectPool", true));
                items.push(MenuItem::option("Add Current/Last Vehicle to Spooner", Action::SpoonerTrackLastVehicle, "Adds your vehicle to Spooner so you can move, pitch, roll, freeze & save it!", true));
                items.push(MenuItem::sep("---Selected Entity Controls (3D)---"));
                let sel_lbl = if hud.total_count == 0 {
                    "None (0)".into()
                } else {
                    format!("#{} / {}", hud.selected_idx + 1, hud.total_count)
                };
                items.push(MenuItem::slider("Selected Entity", sel_lbl, Action::SpoonerSelectProp, "Cycle between your spawned / grabbed entities (Left / Right)", true));
                items.push(MenuItem::slider("Move X (East/West)", format!("{:.1}", hud.selected_pos[0]), Action::SpoonerNudgeX, "Nudge selected entity along X axis (+/- 0.5m)", true));
                items.push(MenuItem::slider("Move Y (North/South)", format!("{:.1}", hud.selected_pos[1]), Action::SpoonerNudgeY, "Nudge selected entity along Y axis (+/- 0.5m)", true));
                items.push(MenuItem::slider("Move Z (Height)", format!("{:.1}", hud.selected_pos[2]), Action::SpoonerNudgeZ, "Raise or lower selected entity (+/- 0.5m)", true));
                items.push(MenuItem::slider("Rotate Yaw", "< +/- 15 deg >".into(), Action::SpoonerRotateYaw, "Rotate selected entity around Z axis (Yaw)", true));
                items.push(MenuItem::slider("Rotate Pitch", "< +/- 15 deg >".into(), Action::SpoonerRotatePitch, "Tilt selected entity nose up/down (Pitch)", true));
                items.push(MenuItem::slider("Rotate Roll", "< +/- 15 deg >".into(), Action::SpoonerRotateRoll, "Bank selected entity left/right (Roll)", true));
                items.push(MenuItem::option("Clone Selected Entity", Action::SpoonerCloneSelected, "Spawns an instant copy of the currently selected entity!", true));
                let bone_idx = usize::from(hook::spooner_attach_bone()) % SPOONER_ATTACH_BONES.len();
                let portals_cnt = hook::portals_active_count();
                items.push(MenuItem::slider("Attach Target (Menya-Car)", SPOONER_ATTACH_TARGETS[att_tgt % SPOONER_ATTACH_TARGETS.len()].into(), Action::SpoonerCycleAttachTarget, "Attach selected Prop/Veh/Ped to Player, Current Vehicle, or Prev Entity!", true));
                items.push(MenuItem::slider("Attach Bone Preset", SPOONER_ATTACH_BONES[bone_idx].into(), Action::SpoonerCycleAttachBone, "Snap attachment anchor to Ped Head/Hands/Spine or Veh Roof/Hood/Bumper/Trunk!", true));
                items.push(MenuItem::toggle("Attach Lock Active", hud.attached, Action::SpoonerToggleAttach, "Locks selected entity to chosen Attach Target with 6-DOF offsets below!", true));
                items.push(MenuItem::slider("Attach Offset X (Side)", format!("{:+.1} m", att[0]), Action::SpoonerAdjustAttachX, "Adjust lateral attachment offset (+/- 0.2m)", true));
                items.push(MenuItem::slider("Attach Offset Y (Ahead)", format!("{:+.1} m", att[1]), Action::SpoonerAdjustAttachY, "Adjust forward attachment offset (+/- 0.2m)", true));
                items.push(MenuItem::slider("Attach Offset Z (Height)", format!("{:+.1} m", att[2]), Action::SpoonerAdjustAttachZ, "Adjust vertical attachment offset (+/- 0.2m)", true));
                items.push(MenuItem::slider("Attach Pitch", format!("{:+.0} deg", att_rot[0]), Action::SpoonerAdjustAttachPitch, "Adjust 6-DOF attachment local Pitch (+/- 15 deg)", true));
                items.push(MenuItem::slider("Attach Roll", format!("{:+.0} deg", att_rot[1]), Action::SpoonerAdjustAttachRoll, "Adjust 6-DOF attachment local Roll (+/- 15 deg)", true));
                items.push(MenuItem::slider("Attach Yaw", format!("{:+.0} deg", att_rot[2]), Action::SpoonerAdjustAttachYaw, "Adjust 6-DOF attachment local Yaw (+/- 15 deg)", true));
                items.push(MenuItem::option("Reset Attach Transform", Action::SpoonerResetAttachTransform, "Resets 6-DOF attachment offsets & angles back to default!", true));
                items.push(MenuItem::slider("Selected Opacity (Alpha)", format!("{}", self.spooner_sel_alpha), Action::SpoonerAdjustSelectedAlpha, "Per-entity SetEntityAlpha transparency (0 Invisible - 255 Solid), saved in JSON!", true));
                items.push(MenuItem::slider("Selected Entity Scale", format!("{:.2}x", self.spooner_sel_scale), Action::SpoonerAdjustSelectedScale, "Per-entity 3D basis scale (0.35x - 3.00x), persisted in Spooner JSON!", true));
                items.push(MenuItem::option("Selected Entity Collision (Unavailable)", Action::SpoonerToggleSelectedCollision, "Requires a verified collision setter; Freeze Position is a separate operation.", false));
                items.push(MenuItem::slider("Ped Task Sequence Runner", SPOONER_TASK_SEQS[self.spooner_task_seq_idx % SPOONER_TASK_SEQS.len()].into(), Action::SpoonerCycleTaskSeq, "Runs continuous multi-step AI task loops on selected Spooner Ped!", true));
                items.push(MenuItem::sep(&format!("---Teleporter Portal Pair ({portals_cnt}/2)---")));
                items.push(MenuItem::option("Drop Portal A Here", Action::SpoonerDropPortal(0), "Drops Portal A at your current XYZ (walk onto A to warp to B)!", true));
                items.push(MenuItem::option("Drop Portal B Here", Action::SpoonerDropPortal(1), "Drops Portal B at your current XYZ (activates live 2-way warp portal)!", true));
                items.push(MenuItem::option("Clear Teleporter Portals", Action::SpoonerDropPortal(2), "Clears both Portal A & Portal B cleanly!", true));
                items.push(MenuItem::sep("---Entity State & Cleanup---"));
                items.push(MenuItem::toggle("Freeze Selected Entity", hud.frozen, Action::SpoonerToggleFreeze, "Toggle physics freeze on selected entity (phys_freeze/unfreeze)", true));
                items.push(MenuItem::toggle("Invincible Selected Entity", hud.invincible, Action::SpoonerToggleGod, "Toggle native damage-proof flag on selected entity", true));
                items.push(MenuItem::option("Delete Selected Entity", Action::SpoonerDeleteSelected, "Safely deletes selected entity via engine DestroyEntity queue", true));
                items.push(MenuItem::option("Clear All Spawned Entities", Action::SpoonerClearAll, "Deletes all entities tracked by Object Spooner", true));
                if !self.live_props.is_empty() {
                    let needle = self.prop_search.to_ascii_lowercase();
                    items.push(MenuItem::sep(&format!("---All Live Sandbox Engine Props ({})---", self.live_props.len())));
                    for (idx, p) in self.live_props.iter().enumerate() {
                        if !needle.is_empty()
                            && !p.name.to_ascii_lowercase().contains(&needle)
                            && !format!("{:016x}", p.hash64).contains(&needle)
                        {
                            continue;
                        }
                        items.push(MenuItem::option(
                            &p.name,
                            Action::SpoonerSpawnLiveProp(idx),
                            &format!("Auto-streams & spawns prop 0x{:016X} ahead (or at crosshair in Spooner Mode)!", p.hash64),
                            true,
                        ).with_preview_spec(PreviewSpec {
                            kind: PreviewKind::Prop,
                            title: p.name.clone(),
                            subtitle: format!("World Prop  •  0x{:08X}", (p.hash64 >> 32) as u32),
                            badge: "PROP".into(),
                            exact_slug: slugify(&p.name),
                            hash_hex: format!("{:016x}", p.hash64),
                            category_slug: "world_prop".into(),
                        }));
                    }
                } else {
                    items.push(MenuItem::sep("---Quick Spawn Props (Launch Game to Scan All)---"));
                    for (idx, prop) in SPOONER_PROPS.iter().enumerate() {
                        items.push(MenuItem::option(prop, Action::SpoonerSpawn(idx), "Spawns live prop from scanned Sandbox Engine prop table!", true).with_preview_spec(PreviewSpec {
                            kind: PreviewKind::Prop,
                            title: (*prop).to_owned(),
                            subtitle: "Object Spooner Prop".into(),
                            badge: "PROP".into(),
                            exact_slug: slugify(prop),
                            hash_hex: String::new(),
                            category_slug: "world_prop".into(),
                        }));
                    }
                }
            }

            SubmenuId::SpoonerDatabase => {
                let hud = hook::spooner_hud_snapshot();
                let entries = hook::spooner_database_snapshot();
                items.push(MenuItem::sep("---Selected Entity Quick Actions---"));
                let sel_tag = if entries.is_empty() {
                    "None".into()
                } else {
                    format!("#{} / {} (0x{:X})", hud.selected_idx + 1, entries.len(), hud.selected_ptr)
                };
                items.push(MenuItem::tag("Active Selection", sel_tag, "Currently targeted entity in Object Spooner Database", true));
                items.push(MenuItem::option("Teleport To Selected Entity", Action::SpoonerTeleportToSelected, "Warps player cleanly beside the selected Spooner entity!", true));
                items.push(MenuItem::option("Bring Selected Entity Here", Action::SpoonerBringSelected, "Warps selected Spooner entity 3.5m in front of player!", true));
                items.push(MenuItem::option("Task Ped: Make Armed Defender", Action::SpoonerTaskSelectedPed(1), "Converts selected Spooner Ped into an Armed Defending Bodyguard!", true));
                items.push(MenuItem::option("Task Ped: Make Armed Attacker", Action::SpoonerTaskSelectedPed(2), "Converts selected Spooner Ped into an Armed Hostile Attacker!", true));
                items.push(MenuItem::option("Task Ped: Hands Up (Surrender)", Action::SpoonerTaskSelectedPed(3), "Issues TASK_HANDS_UP on selected Spooner Ped!", true));
                items.push(MenuItem::option("Task Ped: Use Nearest Scenario", Action::SpoonerTaskSelectedPed(5), "Issues TASK_USE_NEAREST_SCENARIO_TO_POS on selected Spooner Ped!", true));
                items.push(MenuItem::option("Task Ped: Drive Car (Wander)", Action::SpoonerTaskSelectedPed(6), "Warps selected Ped into car & cruises Metro via TASK_VEHICLE_DRIVE_WANDER!", true));
                items.push(MenuItem::option("Task Ped: Chase Me In Vehicle", Action::SpoonerTaskSelectedPed(7), "Warps selected Ped into car & pursues you via TASK_VEHICLE_CHASE!", true));
                items.push(MenuItem::option("Task Ped: Clear All Tasks", Action::SpoonerTaskSelectedPed(4), "Calls CLEAR_PED_TASKS on selected Spooner Ped!", true));
                items.push(MenuItem::option("Clone Selected Entity", Action::SpoonerCloneSelected, "Duplicates selected entity!", true));
                items.push(MenuItem::toggle("Freeze Selected Entity", hud.frozen, Action::SpoonerToggleFreeze, "Freeze/unfreeze selected entity physics", true));
                items.push(MenuItem::toggle("Invincible Selected Entity", hud.invincible, Action::SpoonerToggleGod, "Toggle damage-proof God Mode on selected entity", true));
                items.push(MenuItem::option("Delete Selected Entity", Action::SpoonerDeleteSelected, "Deletes selected entity via DestroyEntity", true));
                items.push(MenuItem::sep(&format!("---Tracked Entities ({})---", entries.len())));
                if entries.is_empty() {
                    items.push(MenuItem::tag("Database Empty", "0 Entities".into(), "Spawn a prop, grab an aimed entity, or spawn a squad ped to populate!", true));
                } else {
                    for (idx, kind, ptr, hash64, frozen, god, attached) in entries {
                        let k_lbl = match kind {
                            1 => "VEH",
                            2 => "PED",
                            _ => "PROP",
                        };
                        let flags = format!(
                            "{}{}{}",
                            if frozen { "F" } else { "-" },
                            if god { "G" } else { "-" },
                            if attached { "A" } else { "-" }
                        );
                        items.push(MenuItem::tick(
                            &format!("#{} [{}] 0x{:08X} ({})", idx + 1, k_lbl, (hash64 >> 32) as u32, flags),
                            idx == hud.selected_idx,
                            Action::SpoonerSelectIndex(idx),
                            &format!("Select {} ptr=0x{:X} hash=0x{:016X} (F=Frozen G=God A=Attached)", k_lbl, ptr, hash64),
                            true,
                        ));
                    }
                }
            }

            SubmenuId::SpoonerSettings => {
                items.push(MenuItem::toggle("Spawn Dynamic Props", self.spooner_dynamic, Action::ToggleSpoonerDynamic, "Enable physics on newly spawned objects", true));
                items.push(MenuItem::toggle("Spawn Invincible Entities", self.spooner_invincible, Action::ToggleSpoonerInvincible, "Newly placed props/vehicles are indestructible", true));
                items.push(MenuItem::toggle("Show Bounding Box", self.spooner_box, Action::ToggleSpoonerBox, "Draw wireframe gizmo around selected entity", true));
            }

            SubmenuId::SpoonerScenes => {
                items.push(MenuItem::option("Save Current Spooner Scene...", Action::OpenTextPrompt(TextPromptKind::SaveSpoonerScene), "Saves all tracked props/vehicles/peds to menyooStuff/Spooner/<name>.json", true));
                items.push(MenuItem::tag("Object Request", hook::scene_load_status(),
                    "Ordinary prop or saved scene status. Prop-only restoration; attachments and collision overrides are not restored.", true));
                items.push(MenuItem::sep(&format!("---Saved Scenes ({})---", self.spooner_scenes.len())));
                if self.spooner_scenes.is_empty() {
                    items.push(MenuItem::tag("No Saved Scenes Yet", "Empty".into(), "Spawn or grab props then choose 'Save Current Spooner Scene...' above!", true));
                } else {
                    for (idx, name) in self.spooner_scenes.iter().enumerate() {
                        items.push(MenuItem::option(
                            name,
                            Action::LoadSpoonerScene(idx),
                            "Queue valid saved props one at a time; vehicles/peds are skipped.",
                            !hook::scene_load_busy() && hook::is_installed(),
                        ));
                    }
                }
            }

            SubmenuId::MiscOptions => {
                items.push(MenuItem::submenu("Studio Presets", SubmenuId::StudioPresets, "Golden Hour Mode, Geo-Fence Alert, Metro Local News & Panic Button", true));
                items.push(MenuItem::submenu("Vision Hax", SubmenuId::VisionHax, "Night Vision, Thermal, Vice 80s Neon & Noir screen filters", true));
                items.push(MenuItem::submenu("HUD Options", SubmenuId::HudOptions, "FPS counter, Speedometer, Analogue Clock, Compass & Bars", true));
                items.push(MenuItem::submenu("Host Engine Tools", SubmenuId::EngineTools, "Frame Cap, Memory Scanner, RVA Inspector & Capture", true));
                items.push(MenuItem::sep("---World Physics & Chaos (LIVE)---"));
                items.push(MenuItem::toggle("Mayhem / Aggressive Traffic", self.mayhem_traffic, Action::ToggleMayhemTraffic, "Floors nearby NPC traffic forward at high speed for wild street mayhem!", true));
                items.push(MenuItem::toggle("Freeze World (Mannequin Photo Mode)", self.freeze_world_photo, Action::ToggleFreezeWorldPhoto, "Freezes nearby NPCs, traffic & world clock mid-action for Photo Cam shots!", true));
                items.push(MenuItem::option("Orbital Strike At Crosshair", Action::OrbitalStrikeAtCrosshair, "Fires a 5-stage cascading sky-to-ground orbital beam at your crosshair!", true));
                items.push(MenuItem::option("Launch Looked-At Car", Action::LaunchLookedAtVehicle, "Launches the exact vehicle under your crosshair +24 m/s skyward!", true));
                items.push(MenuItem::option("Explode Looked-At Car", Action::ExplodeLookedAtVehicle, "Detonates the exact vehicle under your crosshair!", true));
                items.push(MenuItem::toggle("Moon Gravity (0.25x)", self.moon_gravity, Action::ToggleMoonGravity, "LIVE CPhysics::SetGravityScale(0.25) across the entire Metro physics pool!", true));
                items.push(MenuItem::slider("World Gravity Scale", format!("{:.2}x", self.world_gravity), Action::AdjustWorldGravity, "LIVE physics gravity scale (0.05x Zero-G - 2.50x Heavy Earth)", true));
                items.push(MenuItem::option("Reset Gravity (1.00x)", Action::ResetWorldGravity, "Restores standard Earth gravity (9.8 m/s^2)", true));
                items.push(MenuItem::option("Explode Nearby Vehicles", Action::ExplodeNearbyVehicles, "Detonates fireballs at nearby NPC vehicles within 65m (excludes your car!)", true));
                items.push(MenuItem::option("Launch Nearby Vehicles (Car-mageddon)", Action::LaunchNearbyVehicles, "Launches all nearby NPC cars +18 m/s skyward (excludes your car!)", true));
                items.push(MenuItem::option("Launch Nearby Peds Skyward", Action::LaunchNearbyPeds, "Launches nearby Sandbox NPCs +14 m/s upward via SetEntityVelocity!", true));
                items.push(MenuItem::option("Force Push Shockwave (Blast Out)", Action::ForcePushShockwave, "Blasts all nearby vehicles & NPCs radially outward & skyward!", true));
                items.push(MenuItem::toggle("Black Hole Vortex (Pull In Loop)", self.black_hole_mode, Action::ToggleBlackHole, "Swirling gravitational vortex pulling nearby cars & NPCs 18m ahead!", true));
                items.push(MenuItem::toggle("Anti-Gravity Traffic", self.anti_grav_traffic, Action::ToggleAntiGravTraffic, "Floats nearby Sandbox NPC vehicles gently into zero-G air!", true));
                items.push(MenuItem::toggle("Rainbow Traffic Mode", self.rainbow_traffic, Action::ToggleRainbowTraffic, "Cycles vivid neon RGB shader paint on nearby NPC cars!", true));
                items.push(MenuItem::toggle("Ped Riot Mode (All NPCs Brawl!)", self.ped_riot_mode, Action::TogglePedRiot, "Turns nearby Metro pedestrians hostile to each other with live combat AI!", true));
                items.push(MenuItem::option("Make Nearby Peds Surrender", Action::MakeNearbyPedsSurrender, "Orders nearby NPCs within 45m to put their hands up via TASK_HANDS_UP!", true));
                items.push(MenuItem::option("Freeze Nearby Vehicles (60m)", Action::FreezeNearbyVehicles(true), "Freezes nearby NPC traffic in place (excludes your car!)", true));
                items.push(MenuItem::option("Unfreeze Nearby Vehicles (60m)", Action::FreezeNearbyVehicles(false), "Restores physics on frozen nearby traffic", true));
                items.push(MenuItem::option("Freeze Nearby Peds (60m)", Action::FreezeNearbyPeds(true), "Freezes nearby Metro pedestrians in place (excludes bodyguards!)", true));
                items.push(MenuItem::option("Unfreeze Nearby Peds (60m)", Action::FreezeNearbyPeds(false), "Restores movement on frozen nearby pedestrians", true));
                items.push(MenuItem::sep("---Clear Area (LIVE)---"));
                items.push(MenuItem::option("Clear Nearby Vehicles (80m)", Action::ClearNearbyVehicles, "Safely clears NPC traffic around you via DestroyEntity (keeps your car!)", true));
                items.push(MenuItem::option("Clear Nearby Peds (80m)", Action::ClearNearbyPeds, "Safely clears nearby NPCs (keeps player & bodyguards!)", true));
                items.push(MenuItem::option("Clear Nearby Props (50m)", Action::ClearNearbyProps, "Safely clears dynamic props around you via DestroyEntity", true));
                items.push(MenuItem::option("Clear Entire Area (All)", Action::ClearAreaAll, "Clears nearby NPC vehicles, peds & props in one click!", true));
                items.push(MenuItem::sep("---World & Population (LIVE)---"));
                if !proxy {
                    items.push(MenuItem::toggle("EMP / Blackout Mode", self.emp_blackout, Action::ToggleEmpBlackout, "Blackout indirect lighting across Metro City", true));
                }
                items.push(MenuItem::toggle("Disable All NPCs (Ghost Town)", self.disable_all_npcs, Action::ToggleDisableAllNpcs, "Suppresses configured population; optional native scenario/ambient controls. Existing NPCs remain.", true));
                items.push(MenuItem::slider("Ped Density Multiplier", format!("{:.2}x", self.ped_density), Action::AdjustPedDensity, "Ped density 0..3x via mapped globals; optional script-native scenario/ambient supplement", true));
                items.push(MenuItem::toggle("Decreased Ped Population (0.15x)", self.decrease_peds, Action::ToggleDecreasePeds, "Quick shortcut setting all 6 ped density globals to 0.15x (restores 1.00x OFF)", true));
                items.push(MenuItem::toggle("Disable All Traffic (Empty Roads)", self.disable_all_traffic, Action::ToggleDisableAllTraffic, "Suppresses configured traffic; optional script-native random/parked controls. Existing cars remain.", true));
                items.push(MenuItem::slider("Traffic Density Multiplier", format!("{:.2}x", self.veh_density), Action::AdjustVehDensity, "Traffic density 0..3x via mapped globals and optional native supplement", true));
                items.push(MenuItem::tag("Native Population", if crate::native_fitness::population_enabled(&self.rvas) {
                    crate::native_fitness::population_status()
                } else { "Off (RVA globals only)".into() }, "Issued/unavailable masks: 01 scenario/ambient peds, 02 traffic/random/parked vehicles. No density readback.", true));
                items.push(MenuItem::toggle("Decreased Vehicle Population (0.15x)", self.decrease_vehs, Action::ToggleDecreaseVehs, "Quick shortcut setting vehicle traffic density globals to 0.15x", true));
                items.push(MenuItem::sep("---World LOD (Level of Detail)---"));
                let lod_available = hook::lod_available(&self.rvas);
                if !lod_available {
                    items.push(MenuItem::tag("LOD RVA", "Missing / hook off".into(), "Requires override_lodscale_this_frame.", true));
                }
                items.push(MenuItem::slider("World LOD Scale", format!("{:.2}x", hook::active_lod_scale()), Action::AdjustLodScale, "LIVE native OverrideLodscaleThisFrame (0.10x Ultra-Low/FPS - 1.00x Native - 3.00x Ultra Detail)!", hook::lod_available(&self.rvas)));
                items.push(MenuItem::option("LOD Preset: 0.25x Ultra Performance", Action::SetLodScalePreset(25), "Drops distant geometry & foliage to aggressive low-poly LODs for max FPS!", hook::lod_available(&self.rvas)));
                items.push(MenuItem::option("LOD Preset: 0.50x Low Detail", Action::SetLodScalePreset(50), "Halves LOD draw-detail threshold for smoother performance!", hook::lod_available(&self.rvas)));
                items.push(MenuItem::option("LOD Preset: 1.00x Native Default", Action::SetLodScalePreset(100), "Restores standard engine LOD scale (1.00x)!", hook::lod_available(&self.rvas)));
                items.push(MenuItem::option("LOD Preset: 1.75x High Detail", Action::SetLodScalePreset(175), "Pushes high-detail 3D meshes & trees 1.75x farther out!", hook::lod_available(&self.rvas)));
                items.push(MenuItem::option("LOD Preset: 2.50x Ultra Sharp", Action::SetLodScalePreset(250), "Pushes full-detail geometry & foliage 2.50x farther into the distance!", hook::lod_available(&self.rvas)));
                items.push(MenuItem::sep("---Flight, Hydraulics & Explosions---"));
                items.push(MenuItem::toggle("FreeCam (No-Clip Flight)", self.freecam_enabled, Action::ToggleFreeCam, "WASD + Space/Ctrl + Shift turbo free flight across Metro", true));
                items.push(MenuItem::toggle("Jump-Around Mode", self.jump_around, Action::ToggleJumpAround, "Hydraulic lowrider bounce on your current vehicle!", true));
                items.push(MenuItem::toggle("Meteor Shower Mode", self.meteor_shower, Action::ToggleMeteorShower, "LIVE fiery sky & ground explosions raining around player via AddExplosion!", true));
                items.push(MenuItem::option("Trigger Explosion Ahead", Action::TriggerExplosionAhead, "Spawns one live fireball 16m ahead of player via AddExplosion", true));
            }

            SubmenuId::StudioPresets => {
                items.push(MenuItem::sep("---Metro Specials---"));
                items.push(MenuItem::option("Golden Hour Mode", Action::QuirkTrailer1Mode, "2.39:1 bars + Metro Golden Hour + Sunset GI + 0.65x slow-mo", true));
                items.push(MenuItem::option("Metro City 1986 Mode", Action::QuirkVice1986Mode, "Vice 80s Neon Post-FX + Vice Sunset theme + neon sky tint", true));
                items.push(MenuItem::option("Player Squad Panic Button", Action::QuirkPanicButton, "Clears wanted stars, heals/repairs & restores 1.00x speed", true));
                items.push(MenuItem::toggle("Geo-Fence Boundary Alert", self.geofence_alert_mode, Action::QuirkToggleGeoFence, "Triggers Metro DOC boundary alarm every time you teleport", true));
                items.push(MenuItem::toggle("PC Release Delay Counter", self.cfg.uptime_badge, Action::QuirkToggleDelayBadge, "Shows cheeky Sandbox Engine PC release status strip at bottom of screen", true));
                items.push(MenuItem::toggle("Gator Vision (FLIR)", self.cfg.vision_preset == 2, Action::QuirkToggleGatorVision, "Toggle FLIR thermal optics for Wetlands swamp spotting", true));
                items.push(MenuItem::sep("---Breaking News Feed---"));
                items.push(MenuItem::option("Post Metro Local Headline", Action::QuirkMetroManHeadline, "Broadcasts a fresh Metro breaking news ticker", true));
                items.push(MenuItem::option("Why Isn't It F8?", Action::QuirkF8MuscleMemory, "A gentle reminder for 10-year Menyoo muscle memory", true));
            }

            SubmenuId::VisionHax => {
                if has_trainer {
                    let fov_lbl = if self.cam_fov_deg <= 1.0 {
                        "Default".into()
                    } else {
                        format!("{:.0} deg", self.cam_fov_deg)
                    };
                    items.push(MenuItem::toggle("Native Sandbox Engine Night Vision FX", self.native_nightvision, Action::ToggleNativeNightVision, "Engine-native gfx_set_nightvision_fx hardware night vision!", true));
                    items.push(MenuItem::toggle("Native Sandbox Engine Thermal FX", self.native_thermalvision, Action::ToggleNativeThermalVision, "Engine-native gfx_set_thermal_fx hardware FLIR heat vision!", true));
                    items.push(MenuItem::slider("Live Camera FOV", fov_lbl, Action::AdjustCameraFov, "Live cam_fov_deg vertical FOV override (35-115 deg, 0 = Default)!", true));
                    items.push(MenuItem::slider("World LOD Scale", format!("{:.2}x", hook::active_lod_scale()), Action::AdjustLodScale, "LIVE native OverrideLodscaleThisFrame (0.10x Low/FPS - 1.00x Default - 3.00x Ultra)!", hook::lod_available(&self.rvas)));
                }
                items.push(MenuItem::sep("---D3D12 HLSL Color Grading---"));
                items.push(MenuItem::slider("Filter Intensity", format!("{}%", (self.cfg.vision_strength * 100.0).round() as u32), Action::AdjustVisionStrength, "HLSL Post-FX filter blend strength (10% - 100%)", true));
                items.push(MenuItem::slider("Exposure (EV)", format!("{:+.2}", self.cfg.vision_exposure), Action::AdjustVisionExposure, "HLSL exposure stops (-1.00 to +1.50 EV)", true));
                items.push(MenuItem::slider("Contrast", format!("{:.2}x", self.cfg.vision_contrast), Action::AdjustVisionContrast, "HLSL contrast curve (0.50x - 2.00x)", true));
                items.push(MenuItem::slider("Saturation", format!("{:.2}x", self.cfg.vision_saturation), Action::AdjustVisionSaturation, "HLSL color saturation (0.00x B&W - 2.00x Vivid)", true));
                items.push(MenuItem::option("Reset Color Grading", Action::ResetVisionGrading, "Reset preset, exposure, contrast & saturation to stock bypass", true));
                items.push(MenuItem::sep("---HLSL Vision Shaders---"));
                for (idx, (name, desc)) in VISION_PRESETS.iter().enumerate() {
                    items.push(MenuItem::tick(
                        name,
                        self.cfg.vision_preset == idx,
                        Action::SelectVisionPreset(idx),
                        desc,
                        true,
                    ));
                }
            }

            SubmenuId::HudOptions => {
                let pm_label = match self.perfmon_mode {
                    1 => "Force ON",
                    2 => "Force OFF",
                    _ => "Default",
                };
                items.push(MenuItem::toggle("Display FPS Counter", self.cfg.display_fps, Action::ToggleDisplayFps, "Classic Menyoo FPS & frame-time counter (top-right)", true));
                items.push(MenuItem::toggle("Display Telemetry Bar", self.cfg.display_telemetry, Action::ToggleDisplayTelemetry, "Compact FPS/VRAM/RAM live HUD bar", true));
                if !proxy {
                    items.push(MenuItem::slider("Host PerfMon", pm_label.into(), Action::CyclePerfmonWindow, "Show or hide the top-left Win32 PerfMon overlay", true));
                }
                items.push(MenuItem::toggle("Display Clock", self.cfg.display_clock, Action::ToggleDisplayClock, "Digital clock HUD in top-right", true));
                items.push(MenuItem::toggle("Analogue Clock Face", self.cfg.display_analogue_clock, Action::ToggleAnalogueClock, "Classic Menyoo circular analogue watch face", true));
                if has_trainer {
                    items.push(MenuItem::toggle("Digital Speedometer", self.cfg.display_speedo, Action::ToggleDisplaySpeedo, "Bottom-right MPH/KPH speedometer gauge", true));
                    items.push(MenuItem::slider("Speedo Unit", if self.cfg.speedo_kph { "KPH" } else { "MPH" }.into(), Action::ToggleSpeedoKph, "Switch speedometer between MPH and KPH", true));
                    items.push(MenuItem::toggle("Compass Heading", self.cfg.display_compass, Action::ToggleCompass, "Top-center N/E/S/W compass strip", true));
                    items.push(MenuItem::toggle("Display Coords (XYZH)", self.cfg.display_xyzh, Action::ToggleDisplayXyzh, "Classic Menyoo top-right X / Y / Z / Heading live readout", true));
                }
                items.push(MenuItem::toggle("Cinematic Bars (2.39:1)", self.cfg.cinematic_bars, Action::ToggleCinematicBars, "Widescreen film letterbox bars", true));
                items.push(MenuItem::slider("Custom Crosshair", CROSSHAIR_STYLES[self.cfg.crosshair_style].into(), Action::CycleCrosshair, "Centre-screen aiming reticle", true));
                items.push(MenuItem::toggle("Feed Notifications", self.cfg.show_notifications, Action::ToggleShowNotifications, "Show classic bottom-left feed popups", true));
                items.push(MenuItem::toggle("Instructional Buttons", self.cfg.show_instructional, Action::ToggleShowInstructional, "Show bottom-right Select / Back / Exit legend", true));
                items.push(MenuItem::toggle("Show Description Bar", self.cfg.show_description_bar, Action::ToggleShowDescriptionBar, "Optional tooltip box under menu footer (OFF = pure 1:1 Menyoo)", true));
            }

            SubmenuId::EngineTools => {
                let snap = crate::host_bridge::latest_perf();
                let cap_label = FPS_CAPS
                    .get(self.cfg.fps_cap_idx)
                    .map_or("Uncapped", |&(_, l)| l);
                items.push(MenuItem::option("Hot-Reload Config & RVAs (Ctrl+F7)", Action::HotReloadAll, "Reloads menyooConfig.ini, rvas.json, Favourites.ini & WAVs live", true));
                items.push(MenuItem::submenu("Live Memory Scanner", SubmenuId::MemoryScanner, "Scan & edit Float32/Int32 values in live game RAM", true));
                items.push(MenuItem::submenu("RVA Bridge Inspector", SubmenuId::RvaInspector, "Inspect hot-loaded rvas.json pointers & main-thread cheat hook", true));
                if proxy {
                    items.push(MenuItem::option("Save Screenshot (PNG)", Action::SaveOverlayScreenshot, "Captures full-res DX12 backbuffer PNG to menyooStuff/Screenshots/ (SDR & HDR)", true));
                } else {
                    items.push(MenuItem::option("Capture Frame + Targets (F8)", Action::TriggerShaderCapture, "Triggers Host shader_capture report + PNG dump", true));
                }
                items.push(MenuItem::slider("Frame Rate Cap", cap_label.into(), Action::CycleFpsCap, "Universal swapchain frame-pacer cap (Uncapped / 30 / 45 / 60 / 90 / 120)", true));
                items.push(MenuItem::sep("---Live DX12 Stats---"));
                items.push(MenuItem::tag("Frame Rate", format!("{:.1} FPS ({:.1} ms)", snap.fps, snap.frame_ms), "Real-time smoothed frame rate & frametime", true));
                if !proxy || snap.draws > 0 {
                    items.push(MenuItem::tag("Draws / Frame", format!("{:.0} ({:.0}%)", snap.draws, snap.card_busy_pct), "Submitted draw calls & GPU utilization", true));
                }
                items.push(MenuItem::tag("VRAM Usage", format!("{:.1}/{:.1} GB", snap.vram_used_mb as f64 / 1024.0, snap.vram_budget_mb as f64 / 1024.0), "Dedicated GPU memory vs DXGI budget", true));
                items.push(MenuItem::tag("System RAM", format!("{:.1} GB", snap.ram_ws_mb as f64 / 1024.0), "Process working set", true));
                if !proxy || snap.tex_uploaded_mb > 0 {
                    items.push(MenuItem::tag("Textures", format!("{} MB", snap.tex_uploaded_mb), "Bindless texture heap residency", true));
                }
            }

            SubmenuId::MemoryScanner => {
                let ty_lbl = match self.scanner.scan_type {
                    ScanType::Float32 => "Float32",
                    ScanType::Int32 => "Int32",
                };
                let val_lbl = match self.scanner.scan_type {
                    ScanType::Float32 => format!("{:.1}", self.scanner.target_float),
                    ScanType::Int32 => format!("{}", self.scanner.target_int),
                };
                items.push(MenuItem::slider("Value Type", ty_lbl.into(), Action::ScanCycleType, "Toggle between 32-bit Float and 32-bit Integer scan", true));
                items.push(MenuItem::slider("Target Value", val_lbl, Action::ScanAdjustTarget, "Adjust target value (Left/Right) for scan or write", true));
                items.push(MenuItem::option("First Scan (Writable Title RAM)", Action::ScanFirst, &self.scanner.last_status, true));
                items.push(MenuItem::option("Next Scan: Equal to Target", Action::ScanRefine(ScanFilter::Equal), "Filter hits matching current Target Value", true));
                items.push(MenuItem::option("Next Scan: Changed", Action::ScanRefine(ScanFilter::Changed), "Keep only addresses whose value changed", true));
                items.push(MenuItem::option("Next Scan: Unchanged", Action::ScanRefine(ScanFilter::Unchanged), "Keep only addresses whose value stayed identical", true));
                items.push(MenuItem::option("Next Scan: Increased", Action::ScanRefine(ScanFilter::Increased), "Keep only addresses whose value increased", true));
                items.push(MenuItem::option("Next Scan: Decreased", Action::ScanRefine(ScanFilter::Decreased), "Keep only addresses whose value decreased", true));
                items.push(MenuItem::option("Clear Scan Results", Action::ScanClear, "Reset live memory scanner hits", true));
                if !self.scanner.hits.is_empty() {
                    items.push(MenuItem::sep(&format!("---Hits ({}) | Select=Write---", self.scanner.hits.len())));
                    let base = BRIDGE.title_image_base.load(Ordering::Relaxed) as usize;
                    for (idx, &hit) in self.scanner.hits.iter().take(12).enumerate() {
                        let rva_lbl = if base != 0 && hit.addr >= base {
                            format!("+0x{:X}", hit.addr - base)
                        } else {
                            format!("0x{:X}", hit.addr)
                        };
                        let cur_v = self.scanner.format_hit_value(hit);
                        items.push(MenuItem::option(
                            &format!("{rva_lbl}  =  {cur_v}"),
                            Action::ScanWriteHit(idx),
                            "Press Select to safely write Target Value to this address",
                            true,
                        ));
                    }
                }
            }

            SubmenuId::RvaInspector => {
                let status = if self.rvas.loaded {
                    format!("Loaded ({} RVAs)", self.rvas.populated_count())
                } else {
                    "Missing rvas.json".into()
                };
                items.push(MenuItem::tag("RVA Config", status, "Loaded dynamically outside git from menyooStuff/rvas.json", true));
                items.push(MenuItem::toggle("Main-Thread Cheat Hook", hook::is_installed(), Action::ToggleMainHook, "Installs/uninstalls self-validating 5-byte CALL rel32 main-thread dispatcher", true));
                items.push(MenuItem::tag("Main-Thread Ticks", format!("{} / {}", hook::tick_count(), hook::executed_count()), "Frames & executed cheat calls on game simulation thread", true));
                items.push(MenuItem::option("Hot-Reload rvas.json (Ctrl+F7)", Action::HotReloadAll, "Reload RVAs, Favourites, Themes, INI & Sounds live", true));
                items.push(MenuItem::option("Detach Last Spawned Car", Action::UnlockBuiltinCheats, "Detaches g_LastSpawnedCheatVehicleHandle so next spawn won't despawn it", true));
                items.push(MenuItem::sep("---Resolved Pointers---"));
                items.push(MenuItem::tag("LocalPlayerPed*", format!("0x{:X}", self.world.ped_ptr), "Dereferenced CPed pointer", true));
                items.push(MenuItem::tag("In Vehicle", if self.world.in_vehicle { "YES" } else { "NO" }.into(), "g_CurrentPlayerVehicle check", true));
                items.push(MenuItem::tag("Ped Pool", format!("{} / {}", self.world.peds_active, self.world.peds_max), "Active / Max entries in g_PedPool", true));
                items.push(MenuItem::tag("Vehicle Pool", format!("{} / {}", self.world.vehs_active, self.world.vehs_max), "Active / Max entries in g_VehiclePool", true));
                items.push(MenuItem::tag("Object Pool", format!("{} / {}", self.world.objs_active, self.world.objs_max), "Active / Max entries in g_ObjectPool", true));
                let wp_tag = self.world.waypoint_xyz.map_or_else(|| "None".into(), |[x, y, z]| format!("{x:.0}, {y:.0}, {z:.0}"));
                items.push(MenuItem::tag("Active Waypoint", wp_tag, "Live player map / GPS waypoint coordinates", true));
                items.push(MenuItem::tag("Built-In Vehicle Hashes", format!("{} loaded", self.rvas.builtin_vehicles.len()), "64-bit cheat vehicle hashes loaded from rvas.json", true));
                items.push(MenuItem::tag("Live Catalogs (V/P/W)", format!("{} / {} / {}", self.live_vehicles.len(), self.live_props.len(), self.live_weapons.len()), "Discovered Vehicles / Props / Weapons in live RAM", true));
                items.push(MenuItem::tag("Active Loop Mask", format!("0x{:07X} (V:{} P:{} W:{} M:{})", hook::active_loop_mask(), hook::spawn_success_count(), hook::prop_spawn_success_count(), hook::weapons_given_count(), hook::meteors_dropped_count()), "Active main-thread cheat bitmask & live execution counters", true));
            }

            // Exact MAFINS `Settings.cpp` layout + Sound Settings, Keybind & Info Bar toggle!
            SubmenuId::Settings => {
                items.push(MenuItem::submenu("Themes", SubmenuId::SettingsThemes, "16 instant themes: Menyoo Classic Cyan, Vice & all 12 MAFINS themes", true));
                items.push(MenuItem::submenu("Menu Colours", SubmenuId::SettingsColours, "Customize every RGBA element + live swatch preview & Rainbow Mode", true));
                items.push(MenuItem::submenu("Menu Fonts", SubmenuId::SettingsFonts, "Switch Pricedown, Comprime, Chalet, HouseScript & Caps fonts", true));
                items.push(MenuItem::submenu("Menu Position", SubmenuId::SettingsMenuPos, "Reposition menu freely anywhere on screen", true));
                items.push(MenuItem::submenu("Sound Settings", SubmenuId::SettingsSound, "Volume, mute, audio cue tester & custom WAV folder", true));
                if has_trainer {
                    items.push(MenuItem::submenu("FreeCam Keybinds", SubmenuId::SettingsFreeCamBinds, "Rebind FreeCam movement, Up/Down, Turbo & Quick Toggle (WASD / ZQSD / Arrows / Custom)", true));
                }
                items.push(MenuItem::slider("Open Keybind", self.cfg.open_key_label().into(), Action::CycleOpenKey, "Keyboard toggle hotkey (Gamepad is always RB + D-Pad Left)", true));
                items.push(MenuItem::toggle("Gradients", self.cfg.gradients, Action::ToggleGradients, "Classic CommonMenu Gradient_Nav / Gradient_Bgd shading", true));
                items.push(MenuItem::toggle("Titlebox Globe", self.cfg.titlebox_globe, Action::ToggleTitleboxGlobe, "Animated MP_MENU_GLARE halftone globe inside header", true));
                items.push(MenuItem::toggle("Thin Line Over Footer", self.cfg.thin_line_over_footer, Action::ToggleThinLine, "Crisp 1px pure white separator rule above option count bar", true));
                items.push(MenuItem::toggle("Centre Title", self.cfg.centre_title, Action::ToggleCentreTitle, "Center-align header title text", true));
                items.push(MenuItem::toggle("Centre Options", self.cfg.centre_options, Action::ToggleCentreOptions, "Center-align option row labels", true));
                items.push(MenuItem::toggle("Centre Breaks", self.cfg.centre_breaks, Action::ToggleCentreBreaks, "Center-align italic section dividers", true));
                items.push(MenuItem::toggle("Mouse Support", self.cfg.mouse_support, Action::ToggleMouseSupport, "Hover, Left-Click select/slide, Right-Click back & Wheel scroll", true));
                items.push(MenuItem::toggle("Shop Header Banners", self.cfg.category_banners, Action::ToggleCategoryBanners, "Classic Armory & Apex Customs shop banners on shop submenus", true));
                items.push(MenuItem::toggle("Show Item Preview PNGs", self.cfg.show_previews, Action::ToggleShowPreviews, "Floating visual PNG preview cards for Vehicles, Weapons, Peds, Props & Weathers", true));
                items.push(MenuItem::toggle("Show Description Bar", self.cfg.show_description_bar, Action::ToggleShowDescriptionBar, "Optional tooltip box beneath footer (OFF = pure 1:1 Menyoo)", true));
                items.push(MenuItem::toggle("Quick Hotkeys (Alt+H/B/V/T)", self.cfg.quick_hotkeys, Action::ToggleQuickHotkeys, "Alt+H Heal, Alt+B Bullet Time, Alt+V Vision Hax, Alt+T Warp Forward", true));
                items.push(MenuItem::toggle("Sync Menyoo With Config File", self.cfg.sync_with_config, Action::ToggleSyncConfig, "Auto-save settings to menyooStuff/menyooConfig.ini every 30s", true));
                items.push(MenuItem::option("Save Config Now", Action::SaveConfigNow, "Write menyooStuff/menyooConfig.ini immediately", true));
                items.push(MenuItem::option("Reset Menu Settings", Action::ResetMenuSettings, "Restore exact 1:1 Menyoo Classic Cyan defaults", true));
            }

            SubmenuId::SettingsThemes => {
                items.push(MenuItem::option("Save Current Theme As... (.ini)", Action::OpenTextPrompt(TextPromptKind::SaveCustomTheme), "Export your custom colours & fonts to menyooStuff/Themes/", true));
                if !self.custom_themes.is_empty() {
                    items.push(MenuItem::sep("---Saved Custom Themes---"));
                    for (idx, name) in self.custom_themes.iter().enumerate() {
                        items.push(MenuItem::option(
                            name,
                            Action::ApplyCustomTheme(idx),
                            "Load custom theme from menyooStuff/Themes/",
                            true,
                        ));
                    }
                }
                items.push(MenuItem::sep("---16 Built-In Themes---"));
                for (idx, theme) in THEMES.iter().enumerate() {
                    items.push(MenuItem::tick(
                        theme.name,
                        self.cfg.matches_theme(theme),
                        Action::ApplyTheme(idx),
                        "Apply complete colour, gradient & font theme preset",
                        true,
                    ).with_preview(theme.titlebox));
                }
            }

            SubmenuId::SettingsColours => {
                let list = [
                    (ColourTarget::TitleBox, self.cfg.titlebox),
                    (ColourTarget::Background, self.cfg.bg),
                    (ColourTarget::TitleText, self.cfg.titletext),
                    (ColourTarget::OptionText, self.cfg.optiontext),
                    (ColourTarget::SelectedText, self.cfg.selectedtext),
                    (ColourTarget::OptionBreaks, self.cfg.optionbreaks),
                    (ColourTarget::OptionCount, self.cfg.optioncount),
                    (ColourTarget::SelectionBox, self.cfg.selectionhi),
                    (ColourTarget::Accent, self.cfg.accent),
                ];
                for (target, col) in list {
                    items.push(MenuItem::submenu(
                        target.title(),
                        SubmenuId::SettingsColourEdit(target),
                        &format!("RGBA({}, {}, {}, {})", col.r, col.g, col.b, col.a),
                        true,
                    ).with_preview(col));
                }
                items.push(MenuItem::toggle("Rainbow Mode", self.cfg.rainbow_mode, Action::ToggleRainbow, "Classic Menyoo smooth 20ms HSV rainbow titlebox cycle", true));
            }

            SubmenuId::SettingsColourEdit(target) => {
                let col = self.colour_ref(target);
                items.push(MenuItem::slider("Red", format!("{}", col.r), Action::AdjustColourR(target), "Adjust Red channel (0 - 255)", true).with_preview(col));
                items.push(MenuItem::slider("Green", format!("{}", col.g), Action::AdjustColourG(target), "Adjust Green channel (0 - 255)", true).with_preview(col));
                items.push(MenuItem::slider("Blue", format!("{}", col.b), Action::AdjustColourB(target), "Adjust Blue channel (0 - 255)", true).with_preview(col));
                items.push(MenuItem::slider("Opacity", format!("{}", col.a), Action::AdjustColourA(target), "Adjust Alpha transparency (0 - 255)", true).with_preview(col));
                items.push(MenuItem::sep("---Presets---"));
                for (idx, (name, rgb)) in PRESET_COLOURS.iter().enumerate() {
                    let matched = col.r == rgb[0] && col.g == rgb[1] && col.b == rgb[2];
                    items.push(MenuItem::tick(
                        name,
                        matched,
                        Action::ApplyPresetColour(target, idx),
                        "Apply preset RGB colour",
                        true,
                    ).with_preview(Rgba::new(rgb[0], rgb[1], rgb[2], 255)));
                }
            }

            SubmenuId::SettingsFonts => {
                items.push(MenuItem::submenu("Title", SubmenuId::SettingsFontEdit(FontTarget::Title), self.cfg.font_title.name(), true));
                items.push(MenuItem::submenu("Options", SubmenuId::SettingsFontEdit(FontTarget::Options), self.cfg.font_options.name(), true));
                items.push(MenuItem::submenu("Selected Option", SubmenuId::SettingsFontEdit(FontTarget::Selection), self.cfg.font_selection.name(), true));
                items.push(MenuItem::submenu("Option Breaks", SubmenuId::SettingsFontEdit(FontTarget::Breaks), self.cfg.font_breaks.name(), true));
            }

            SubmenuId::SettingsFontEdit(target) => {
                let cur = self.font_ref(target);
                for f in MenuFont::ALL {
                    items.push(MenuItem::tick(
                        f.name(),
                        cur == f,
                        Action::SetFont(target, f),
                        "Switch typography style immediately",
                        true,
                    ));
                }
            }

            SubmenuId::SettingsMenuPos => {
                items.push(MenuItem::slider("Offset X", format!("{:.1}%", (self.cfg.menu_pos_x + 0.06) * 100.0), Action::AdjustMenuPosX, "Move menu horizontally (Left / Right)", true));
                items.push(MenuItem::slider("Offset Y", format!("{:.1}%", (self.cfg.menu_pos_y + 0.076) * 100.0), Action::AdjustMenuPosY, "Move menu vertically (Left / Right)", true));
                items.push(MenuItem::option("Reset Default Position", Action::ResetMenuPos, "Snap menu back to classic top-left anchor", true));
            }

            SubmenuId::SettingsSound => {
                items.push(MenuItem::toggle("Menu Sounds", self.cfg.sound_enabled, Action::ToggleSoundEnabled, "Enable authentic Sandbox frontend audio cues", true));
                items.push(MenuItem::slider("Sound Volume", format!("{}%", self.cfg.sound_volume), Action::AdjustSoundVolume, "Master menu audio volume (0% - 100%)", true));
                items.push(MenuItem::option("Reload Custom WAVs", Action::ReloadCustomSounds, "Scan menyooStuff/Sounds/*.wav for custom Classic Sandbox rips", true));
                items.push(MenuItem::sep("---Test Frontend Cues---"));
                for cue in [
                    MenuSound::FocusIn,
                    MenuSound::NavUpDown,
                    MenuSound::NavLeftRight,
                    MenuSound::Select,
                    MenuSound::Back,
                    MenuSound::TextArrive,
                    MenuSound::Error,
                ] {
                    items.push(MenuItem::option(
                        cue.display_name(),
                        Action::TestSound(cue),
                        "Press Select to audition sound cue",
                        true,
                    ));
                }
            }

            SubmenuId::SettingsFreeCamBinds => {
                let row_lbl = |slot: u8, vk: u8| -> String {
                    if self.pending_rebind == Some(slot) {
                        "<Press Key...>".into()
                    } else {
                        vk_name(vk)
                    }
                };
                items.push(MenuItem::sep("---Enter=Capture Key | Left/Right=Cycle---"));
                items.push(MenuItem::slider("Move Forward", row_lbl(0, self.cfg.freecam_fwd_vk), Action::RebindFreeCam(0), "Press Enter then any key to bind (Esc=Cancel), or Left/Right to cycle", true));
                items.push(MenuItem::slider("Move Backward", row_lbl(1, self.cfg.freecam_back_vk), Action::RebindFreeCam(1), "Press Enter then any key to bind (Esc=Cancel), or Left/Right to cycle", true));
                items.push(MenuItem::slider("Strafe Left", row_lbl(2, self.cfg.freecam_left_vk), Action::RebindFreeCam(2), "Press Enter then any key to bind (Esc=Cancel), or Left/Right to cycle", true));
                items.push(MenuItem::slider("Strafe Right", row_lbl(3, self.cfg.freecam_right_vk), Action::RebindFreeCam(3), "Press Enter then any key to bind (Esc=Cancel), or Left/Right to cycle", true));
                items.push(MenuItem::slider("Move Up (Ascend)", row_lbl(4, self.cfg.freecam_up_vk), Action::RebindFreeCam(4), "Press Enter then any key to bind (Esc=Cancel), or Left/Right to cycle", true));
                items.push(MenuItem::slider("Move Down (Descend)", row_lbl(5, self.cfg.freecam_down_vk), Action::RebindFreeCam(5), "Press Enter then any key to bind (Esc=Cancel), or Left/Right to cycle", true));
                items.push(MenuItem::slider("Turbo Boost (4x)", row_lbl(6, self.cfg.freecam_turbo_vk), Action::RebindFreeCam(6), "Hold during FreeCam for 4x speed (Gamepad A always works too)", true));
                items.push(MenuItem::slider("Quick Toggle Hotkey", row_lbl(7, self.cfg.freecam_toggle_vk), Action::RebindFreeCam(7), "Optional 1-key FreeCam toggle while menu is closed (Backspace=None)", true));
                items.push(MenuItem::sep("---Instant Keyboard Presets---"));
                items.push(MenuItem::option("Preset: WASD (QWERTY)", Action::ApplyFreeCamPreset(0), "W/S/A/D + Space/Ctrl + Shift", true));
                items.push(MenuItem::option("Preset: ZQSD (AZERTY)", Action::ApplyFreeCamPreset(1), "Z/S/Q/D + Space/Ctrl + Shift (French/Belgian AZERTY)", true));
                items.push(MenuItem::option("Preset: WASD + E / Q Vertical", Action::ApplyFreeCamPreset(2), "W/S/A/D + E (Up) / Q (Down) + Shift", true));
                items.push(MenuItem::option("Preset: Arrows + PgUp / PgDn", Action::ApplyFreeCamPreset(3), "Arrow keys + PgUp/PgDn + Shift", true));
                items.push(MenuItem::option("Preset: Numpad Flight", Action::ApplyFreeCamPreset(4), "Num8/Num2/Num4/Num6 + Num9/Num3 + Num+", true));
                items.push(MenuItem::option("Reset FreeCam Keybinds", Action::ResetFreeCamBinds, "Restore default WASD + Space/Ctrl + Shift (Toggle: None)", true));
            }
        }
        for item in &mut items {
            gate_schema13_item(item, &self.rvas);
        }
        items
    }

    fn freecam_slot_name(slot: u8) -> &'static str {
        match slot {
            0 => "Move Forward",
            1 => "Move Backward",
            2 => "Strafe Left",
            3 => "Strafe Right",
            4 => "Move Up",
            5 => "Move Down",
            6 => "Turbo Boost",
            7 => "Quick Toggle",
            _ => "FreeCam",
        }
    }

    pub fn freecam_vk(&self, slot: u8) -> u8 {
        match slot {
            0 => self.cfg.freecam_fwd_vk,
            1 => self.cfg.freecam_back_vk,
            2 => self.cfg.freecam_left_vk,
            3 => self.cfg.freecam_right_vk,
            4 => self.cfg.freecam_up_vk,
            5 => self.cfg.freecam_down_vk,
            6 => self.cfg.freecam_turbo_vk,
            7 => self.cfg.freecam_toggle_vk,
            _ => 0,
        }
    }

    pub fn set_freecam_vk(&mut self, slot: u8, vk: u8) {
        match slot {
            0 => self.cfg.freecam_fwd_vk = vk,
            1 => self.cfg.freecam_back_vk = vk,
            2 => self.cfg.freecam_left_vk = vk,
            3 => self.cfg.freecam_right_vk = vk,
            4 => self.cfg.freecam_up_vk = vk,
            5 => self.cfg.freecam_down_vk = vk,
            6 => self.cfg.freecam_turbo_vk = vk,
            7 => self.cfg.freecam_toggle_vk = vk,
            _ => {}
        }
    }

    /// Completes an interactive "Press Any Key" FreeCam rebind and persists it to `menyooConfig.ini`.
    pub fn finish_rebind(&mut self, vk: u8) {
        let Some(slot) = self.pending_rebind.take() else {
            return;
        };
        // Normalize left/right modifier keys to unified VK_SHIFT / VK_CONTROL / VK_MENU.
        let norm_vk = match vk {
            0xA0 | 0xA1 => 0x10,
            0xA2 | 0xA3 => 0x11,
            0xA4 | 0xA5 => 0x12,
            other => other,
        };
        self.set_freecam_vk(slot, norm_vk);
        self.sync_bridge();
        if self.cfg.sync_with_config {
            let _ = self.cfg.save(&self.stuff_dir);
        }
        sound::play(MenuSound::Select);
        let label = Self::freecam_slot_name(slot);
        let key_str = vk_name(norm_vk);
        self.push_toast(
            "FreeCam Keybinds",
            label,
            &format!("Bound to {key_str} (saved)."),
            Duration::from_secs(3),
            true,
        );
        self.dirty = true;
    }

    pub fn cancel_rebind(&mut self) {
        if self.pending_rebind.take().is_some() {
            BRIDGE.awaiting_rebind.store(false, Ordering::Relaxed);
            sound::play(MenuSound::Back);
            self.dirty = true;
        }
    }

    /// Toggles FreeCam via the optional customizable Quick Toggle hotkey while menu is closed.
    pub fn trigger_freecam_toggle_hotkey(&mut self) {
        if crate::is_proxy_mode() && !hook::is_installed() {
            return;
        }
        self.execute(Action::ToggleFreeCam, 0);
        sound::play(MenuSound::Select);
        self.dirty = true;
    }

    fn colour_ref(&self, target: ColourTarget) -> Rgba {
        match target {
            ColourTarget::TitleBox => self.cfg.titlebox,
            ColourTarget::Background => self.cfg.bg,
            ColourTarget::TitleText => self.cfg.titletext,
            ColourTarget::OptionText => self.cfg.optiontext,
            ColourTarget::SelectedText => self.cfg.selectedtext,
            ColourTarget::OptionBreaks => self.cfg.optionbreaks,
            ColourTarget::OptionCount => self.cfg.optioncount,
            ColourTarget::SelectionBox => self.cfg.selectionhi,
            ColourTarget::Accent => self.cfg.accent,
        }
    }

    fn colour_mut(&mut self, target: ColourTarget) -> &mut Rgba {
        match target {
            ColourTarget::TitleBox => &mut self.cfg.titlebox,
            ColourTarget::Background => &mut self.cfg.bg,
            ColourTarget::TitleText => &mut self.cfg.titletext,
            ColourTarget::OptionText => &mut self.cfg.optiontext,
            ColourTarget::SelectedText => &mut self.cfg.selectedtext,
            ColourTarget::OptionBreaks => &mut self.cfg.optionbreaks,
            ColourTarget::OptionCount => &mut self.cfg.optioncount,
            ColourTarget::SelectionBox => &mut self.cfg.selectionhi,
            ColourTarget::Accent => &mut self.cfg.accent,
        }
    }

    fn font_ref(&self, target: FontTarget) -> MenuFont {
        match target {
            FontTarget::Title => self.cfg.font_title,
            FontTarget::Options => self.cfg.font_options,
            FontTarget::Selection => self.cfg.font_selection,
            FontTarget::Breaks => self.cfg.font_breaks,
        }
    }

    pub(crate) fn execute(&mut self, action: Action, dir: i32) {
        let step_dir = if dir == 0 { 1 } else { dir };
        match action {
            Action::None => {}
            Action::OpenSub(sub) => self.enter_sub(sub),
            Action::OpenTextPrompt(kind) => self.open_text_prompt(kind),

            // --- Player & LIVE Controls ---
            Action::ReplenishPlayer => {
                if hook::enqueue(MainThreadCmd::ReplenishAndRepair) {
                    self.push_toast("Player Replenish", "Pending", "Replenish request queued.", Duration::from_secs(3), false);
                } else {
                    self.push_toast("Menyoo", "Hook Off", "Enable Main-Thread Cheat Hook in RVA Inspector first.", Duration::from_secs(4), false);
                }
            }
            Action::TogglePlayerInvincible => {
                let next = !self.player_invincible;
                if !hook::enqueue(MainThreadCmd::SetPlayerGodMode(next)) {
                    self.push_toast("Player God Mode", "Unavailable", "Main-thread hook unavailable or command queue full.", Duration::from_secs(4), false);
                    return;
                }
                self.player_invincible = next;
                self.sync_hook_loops();
                self.push_toast(
                    "",
                    "",
                    if self.player_invincible {
                        "God Mode requested; waiting for proof readback."
                    } else {
                        "God Mode disabled; owned bits will be restored during gameplay."
                    },
                    Duration::from_secs(4),
                    false,
                );
            }
            Action::TogglePlayerInvisible => {
                if !self.player_invisible && (!hook::is_installed() || self.rvas.fn_set_entity_alpha == 0 || self.rvas.fn_reset_entity_alpha == 0) {
                    self.push_toast("Invisibility", "Unavailable", "Main-thread hook and alpha set/reset RVAs required.", Duration::from_secs(4), false);
                    return;
                }
                self.player_invisible = !self.player_invisible;
                self.sync_hook_loops();
                self.push_toast(
                    "",
                    "",
                    if self.player_invisible {
                        "Invisibility requested; see Visibility State."
                    } else {
                        "Invisibility released; First-Person hiding may still apply."
                    },
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::ToggleNoRagdoll => {
                let next = !self.player_no_ragdoll;
                if !hook::enqueue(MainThreadCmd::SetPedNoRagdoll(next)) {
                    self.push_toast("No Ragdoll", "Unavailable", "Main-thread hook unavailable or command queue full.", Duration::from_secs(4), false);
                    return;
                }
                self.player_no_ragdoll = next;
                self.sync_hook_loops();
                self.push_toast(
                    "",
                    "",
                    if self.player_no_ragdoll {
                        "No Ragdoll requested."
                    } else {
                        "No Ragdoll disabled; original bit restored if no Seatbelt override remains."
                    },
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::ToggleSeatbelt => {
                let next = !self.player_seatbelt;
                if !hook::enqueue(MainThreadCmd::SetSeatbelt(next)) {
                    self.push_toast("Seatbelt", "Unavailable", "Main-thread hook unavailable or command queue full.", Duration::from_secs(4), false);
                    return;
                }
                self.player_seatbelt = next;
                self.sync_hook_loops();
                self.push_toast(
                    "",
                    "",
                    if self.player_seatbelt {
                        "Seatbelt requested; anti-eject and in-vehicle ragdoll override."
                    } else {
                        "Seatbelt disabled; ragdoll baseline restoration queued."
                    },
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::ToggleSuperRun => {
                self.player_super_run = !self.player_super_run;
                self.sync_hook_loops();
                self.push_toast(
                    "",
                    "",
                    if self.player_super_run {
                        "Super Run ON — Hold W + Shift on foot for Metro Flash speed!"
                    } else {
                        "Super Run OFF."
                    },
                    Duration::from_secs(4),
                    false,
                );
            }
            Action::ToggleSuperJump => {
                self.player_super_jump = !self.player_super_jump;
                self.sync_hook_loops();
                self.push_toast(
                    "",
                    "",
                    if self.player_super_jump {
                        "Super Jump ON — Native PLAYER_RESET_FLAG_SUPER_JUMP_ON active!"
                    } else {
                        "Super Jump OFF."
                    },
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::ToggleNeverWanted => {
                self.player_never_wanted = !self.player_never_wanted;
                if self.player_never_wanted {
                    self.player_wanted_level = 0;
                    let _ = hook::enqueue(MainThreadCmd::SetWantedLevel(0));
                }
                self.sync_hook_loops();
                self.push_toast(
                    "",
                    "",
                    if self.player_never_wanted {
                        "Never Wanted ON — Metro PD mysteriously lost your license plate."
                    } else {
                        "Never Wanted OFF — Metro PD remembers who you are."
                    },
                    Duration::from_secs(4),
                    false,
                );
            }
            Action::AdjustWantedLevel => {
                self.player_wanted_level = (self.player_wanted_level + step_dir).clamp(0, 6);
                if self.player_wanted_level > 0 {
                    self.player_never_wanted = false;
                    self.sync_hook_loops();
                }
                let _ = hook::enqueue(MainThreadCmd::SetWantedLevel(self.player_wanted_level));
                if self.player_wanted_level == 5 {
                    self.push_toast("Metro PD", "5 STARS", "Every state trooper and tactical unit in Metro is en route.", Duration::from_secs(4), false);
                } else if self.player_wanted_level == 6 {
                    self.push_toast("Metro National Guard", "6 STARS (UNCAPPED!)", "Maximum 6-Star military alert engaged across Metro!", Duration::from_secs(5), true);
                }
            }
            Action::ToggleBuiltInCheatFlag(idx) => {
                if hook::enqueue(MainThreadCmd::ToggleBuiltInCheatFlag(idx)) {
                    self.push_toast("Built-In Cheat", "LIVE Toggle", &format!("Toggled g_CheatFlags[{idx}]"), Duration::from_secs(3), false);
                } else {
                    // Direct safe byte toggle even without main-thread hook!
                    let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
                    if base != 0 && self.rvas.cheat_flags_base != 0 {
                        let addr = (base + self.rvas.cheat_flags_base + idx as u64) as usize;
                        if let Some(cur) = trainer::safe_read::<u8>(addr) {
                            let _ = trainer::safe_write::<u8>(addr, cur ^ 1);
                            self.push_toast("Built-In Cheat", "Direct RAM Toggle", &format!("g_CheatFlags[{idx}] = {}", cur ^ 1), Duration::from_secs(3), false);
                        }
                    } else {
                        self.push_toast("Built-In Cheat", "Preview Mode", &format!("g_CheatFlags[{idx}] ready for live title."), Duration::from_secs(3), false);
                    }
                }
            }
            Action::TogglePlayerProof(flag) => {
                let bit = 1u32 << flag;
                let next_on = (self.player_proofs_mask & bit) == 0;
                if !hook::enqueue(MainThreadCmd::SetPlayerDamageProofFlag { flag, enable: next_on }) {
                    self.push_toast("Damage Proofs", "Unavailable", "Main-thread hook unavailable or command queue full.", Duration::from_secs(4), false);
                    return;
                }
                if next_on {
                    self.player_proofs_mask |= bit;
                } else {
                    self.player_proofs_mask &= !bit;
                }
                self.push_toast(
                    "Damage Proofs",
                    if next_on { "Enable requested" } else { "Release requested" },
                    &format!("Proof {flag}; see Protection State for tracking."),
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::ToggleInfStamina => {
                if !self.player_inf_stamina && (!hook::is_installed() || (!crate::native_fitness::enabled(&self.rvas) && hook::survival_refill_available(&self.rvas) & hook::REFILL_STAMINA == 0)) {
                    self.push_toast("Player Options", "Unavailable", "Native backend or stamina refill RVAs, and game hook required.", Duration::from_secs(4), false);
                    return;
                }
                self.player_inf_stamina = !self.player_inf_stamina;
                self.sync_hook_loops();
                self.push_toast(
                    "Player Options",
                    "Infinite Stamina",
                    if self.player_inf_stamina { "Infinite Stamina ON." } else { "Infinite Stamina OFF." },
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::ForcePlayerSkyfall => {
                if hook::enqueue(MainThreadCmd::ForcePlayerSkyfall) {
                    self.push_toast("Player Options", "Skyfall!", "Launched +26 m/s skyward!", Duration::from_secs(3), true);
                }
            }
            Action::RandomizeWardrobe => {
                if hook::enqueue(MainThreadCmd::RandomizePlayerWardrobe) {
                    self.push_toast("Player Options", "Wardrobe", "Applied native SetPedRandomVariation!", Duration::from_secs(3), true);
                }
            }
            Action::AdjustStaminaMultiplier { recharge } => {
                let index = if recharge { 1 } else { 0 };
                self.stamina_multiplier_steps[index] =
                    (i32::from(self.stamina_multiplier_steps[index]) + step_dir).clamp(0, 20) as u8;
            }
            Action::CycleCashAmount => {
                if step_dir != 0 {
                    self.cash_amount_index = (self.cash_amount_index as i32 + step_dir)
                        .clamp(0, CASH_AMOUNTS.len() as i32 - 1) as usize;
                }
            }
            Action::RefreshCashBalances => {
                if hook::enqueue(MainThreadCmd::RefreshCashBalances) {
                    self.push_toast("Cash & Bank", "Pending", "Balance query queued.", Duration::from_secs(2), false);
                } else {
                    self.push_toast("Cash & Bank", "Unavailable", "Hook unavailable or command queue full.", Duration::from_secs(3), false);
                }
            }
            Action::AdjustWardrobeSeed => {
                self.wardrobe_seed = ((self.wardrobe_seed as i32 + step_dir).rem_euclid(256)) as u32;
                let _ = hook::enqueue(MainThreadCmd::SetPedWardrobeSeed(self.wardrobe_seed));
            }
            Action::ApplyWardrobeSeed => {
                if hook::enqueue(MainThreadCmd::SetPedWardrobeSeed(self.wardrobe_seed)) {
                    self.push_toast(
                        "Wardrobe",
                        "Outfit Applied",
                        &format!("Applied deterministic outfit Seed #{}!", self.wardrobe_seed),
                        Duration::from_secs(3),
                        true,
                    );
                }
            }
            Action::LoadSavedOutfit(idx) => {
                if let Some(name) = self.saved_outfits.get(idx).cloned()
                    && let Some(o) = trainer::load_outfit(&self.stuff_dir, &name)
                {
                    self.wardrobe_seed = o.seed;
                    if o.outfit_handle != 0 {
                        let _ = hook::enqueue(MainThreadCmd::ApplyPedOutfitHandle(o.outfit_handle));
                    } else {
                        let _ = hook::enqueue(MainThreadCmd::SetPedWardrobeSeed(o.seed));
                    }
                    self.push_toast(
                        "Wardrobe",
                        "Loaded Outfit",
                        &format!("Applied \"{}\"!", o.name),
                        Duration::from_secs(3),
                        true,
                    );
                }
            }
            Action::ScanLivePeds => {
                self.rescan_live_peds(false);
                self.current_op = 0;
                self.clamp_selection(true);
            }
            Action::ClearPedSearch => {
                self.ped_search.clear();
                self.current_op = 0;
                self.clamp_selection(true);
            }
            Action::SpawnLivePed { idx, bodyguard } => {
                if self.live_peds.is_empty() {
                    self.rescan_live_peds(false);
                }
                if let Some(p) = self.live_peds.get(idx).cloned() {
                    let role = if bodyguard { self.ped_spawn_role } else { 0 };
                    let (wep_hash, wep_name) = self.selected_ped_weapon();
                    let inv = role == 1 && self.ped_spawn_invincible;
                    if hook::enqueue(MainThreadCmd::SpawnPedEx {
                        hash64: p.hash64,
                        role,
                        weapon_hash32: if role == 0 { 0 } else { wep_hash },
                        invincible: inv,
                        add_to_spooner: true,
                    }) {
                        self.sync_hook_loops();
                        let role_lbl = PED_SPAWN_ROLES[(role as usize) % PED_SPAWN_ROLES.len()];
                        self.push_toast(
                            "Peds & Squad AI",
                            role_lbl,
                            &format!("Spawning {} armed with {}!", p.name, wep_name),
                            Duration::from_secs(3),
                            true,
                        );
                    } else {
                        self.push_toast("Ped Spawner", "Hook Off", "Enable Main-Thread Hook in RVA Inspector first.", Duration::from_secs(4), false);
                    }
                }
            }
            Action::ToggleBodyguardFollow => {
                self.bodyguard_follow = !self.bodyguard_follow;
                self.sync_hook_loops();
            }
            Action::ClearBodyguards => {
                let _ = hook::enqueue(MainThreadCmd::ClearBodyguards);
                self.sync_hook_loops();
                self.push_toast("Peds & Bodyguards", "Cleared", "Dismissed all spawned bodyguards.", Duration::from_secs(3), false);
            }
            Action::ToggleAutoClean => {
                self.player_auto_clean = !self.player_auto_clean;
                self.sync_hook_loops();
                self.push_toast("", "", if self.player_auto_clean { "Auto-Clean ON." } else { "Auto-Clean OFF." }, Duration::from_secs(3), false);
            }
            Action::ToggleIgnored => {
                self.player_ignored = !self.player_ignored;
                if self.player_ignored {
                    self.player_wanted_level = 0;
                }
                self.sync_hook_loops();
                let _ = hook::enqueue(MainThreadCmd::SetIgnoredByAll(self.player_ignored));
                self.push_toast(
                    "",
                    "",
                    if self.player_ignored {
                        "Ignored By Everyone ON — Police & Sandbox NPCs completely ignore you!"
                    } else {
                        "Ignored By Everyone OFF — NPC & police awareness restored."
                    },
                    Duration::from_secs(4),
                    false,
                );
            }
            Action::ToggleFreeCam => {
                if !self.freecam_enabled && (self.freeze_world_photo || hook::photo_freeze_active()) {
                    self.push_toast("No-Clip", "Unavailable", "Release Freeze World and resume gameplay first.", Duration::from_secs(4), false);
                    return;
                }
                if !self.freecam_enabled && (!hook::is_installed() || self.rvas.fn_phys_freeze == 0 || self.rvas.fn_phys_unfreeze == 0) {
                    self.push_toast("No-Clip", "Unavailable", "Main-thread hook and freeze/unfreeze RVAs required.", Duration::from_secs(4), false);
                    return;
                }
                self.freecam_enabled = !self.freecam_enabled;
                if self.freecam_enabled {
                    self.detached_cam_mode = false;
                }
                self.sync_hook_loops();
                self.push_toast(
                    "",
                    "",
                    if self.freecam_enabled {
                        "No-Clip requested; close menu to fly after target acquisition."
                    } else {
                        "No-Clip released; Vehicle Freeze may still own the target."
                    },
                    Duration::from_secs(5),
                    true,
                );
            }
            Action::AdjustNoclipSpeed => {
                self.noclip_speed = ((self.noclip_speed + step_dir as f32 * 0.25) * 4.0).round() / 4.0;
                self.noclip_speed = self.noclip_speed.clamp(0.25, 5.0);
                self.sync_hook_loops();
            }

            Action::ToggleMouseLookLive => {
                BRIDGE.toggle_mouse_look_req.store(true, Ordering::Release);
            }
            Action::AdjustMouseSens => {
                self.mouse_sens = ((self.mouse_sens + step_dir as f32 * 0.05) * 20.0).round() / 20.0;
                self.mouse_sens = self.mouse_sens.clamp(0.10, 4.00);
                BRIDGE.kbm_override.store(true, Ordering::Release);
                self.sync_bridge();
            }
            Action::AdjustMouseDeadzone => {
                self.mouse_deadzone = ((self.mouse_deadzone + step_dir as f32 * 0.02) * 50.0).round() / 50.0;
                self.mouse_deadzone = self.mouse_deadzone.clamp(0.0, 0.50);
                BRIDGE.kbm_override.store(true, Ordering::Release);
                self.sync_bridge();
            }
            Action::ToggleMouseInvertY => {
                self.mouse_invert_y = !self.mouse_invert_y;
                BRIDGE.kbm_override.store(true, Ordering::Release);
                self.sync_bridge();
            }
            Action::ToggleAutoSprint => {
                self.auto_sprint = !self.auto_sprint;
                self.sync_bridge();
                self.push_toast(
                    "Menyoo Controls",
                    "LIVE Input Assist",
                    if self.auto_sprint { "Auto-Sprint ON" } else { "Auto-Sprint OFF" },
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::ToggleDisableRumble => {
                self.disable_rumble = !self.disable_rumble;
                self.sync_bridge();
            }
            Action::TestRumble => {
                BRIDGE.test_rumble_ticks.store(32, Ordering::Release);
                self.push_toast("Menyoo Controls", "Haptics", "Sent rumble pulse to Slot 0 pad.", Duration::from_secs(2), false);
            }

            // --- Vehicle ---
            Action::SpawnVehicle(idx) => {
                if let Some((name, _)) = VEHICLE_CATALOG.get(idx) {
                    self.push_toast("Vehicle Spawner", "Preview Mode", &format!("{name}: launch Sandbox Engine to auto-scan all real models."), Duration::from_secs(3), false);
                }
            }
            Action::SpawnBuiltInVehicle(idx) => {
                if let Some(v) = self.rvas.builtin_vehicles.get(idx).cloned() {
                    if hook::enqueue(MainThreadCmd::SpawnVehicleHash64 {
                        hash64: v.hash64,
                        keep_prev: self.cfg.keep_spawned_vehicles,
                        warp_inside: self.cfg.spawn_inside_vehicle,
                    }) {
                        self.push_toast(
                            "Vehicle Spawner",
                            "Queued",
                            &format!("{}; waiting for model and vehicle verification.", v.name),
                            Duration::from_secs(3),
                            false,
                        );
                    } else {
                        self.push_toast(
                            "Vehicle Spawner",
                            "Hook Off",
                            "Enable Main-Thread Cheat Hook in RVA Inspector first.",
                            Duration::from_secs(4),
                            false,
                        );
                    }
                }
            }
            Action::SpawnLiveVehicle(idx) => {
                if let Some(v) = self.live_vehicles.get(idx).cloned() {
                    if hook::enqueue(MainThreadCmd::SpawnVehicleHash64 {
                        hash64: v.hash64,
                        keep_prev: self.cfg.keep_spawned_vehicles,
                        warp_inside: self.cfg.spawn_inside_vehicle,
                    }) {
                        self.push_toast(
                            "Vehicle Spawner",
                            "Queued",
                            &format!("{} [{}]; waiting for verification.", v.name, v.category),
                            Duration::from_secs(3),
                            false,
                        );
                    } else {
                        self.push_toast(
                            "Vehicle Spawner",
                            "Hook Off",
                            "Enable Main-Thread Cheat Hook in RVA Inspector first.",
                            Duration::from_secs(4),
                            false,
                        );
                    }
                }
            }
            Action::ScanLiveVehicles => {
                self.rescan_live_vehicles(false);
                self.current_op = 0;
                self.clamp_selection(true);
            }
            Action::CycleVehicleCategory => {
                self.veh_category_idx = ((self.veh_category_idx as i32 + step_dir)
                    .rem_euclid(VEHICLE_CATEGORIES.len() as i32)) as usize;
                self.clamp_selection(true);
            }
            Action::ToggleKeepSpawnedVehicles => {
                self.cfg.keep_spawned_vehicles = !self.cfg.keep_spawned_vehicles;
            }
            Action::ToggleSpawnInsideVehicle => {
                self.cfg.spawn_inside_vehicle = !self.cfg.spawn_inside_vehicle;
                self.push_toast(
                    "Vehicle Spawner",
                    "Spawn Inside",
                    if self.cfg.spawn_inside_vehicle {
                        "Auto-warp into driver's seat ON!"
                    } else {
                        "Spawn in front of player (ground-drop) mode."
                    },
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::WarpIntoLastVehicle => {
                if hook::enqueue(MainThreadCmd::WarpIntoLastSpawnedVehicle) {
                    self.push_toast("Menyoo Vehicle", "Driver Seat", "Warped into last spawned vehicle!", Duration::from_secs(3), true);
                }
            }
            Action::ClearVehicleSearch => {
                self.vehicle_search.clear();
                self.current_op = 0;
                self.clamp_selection(true);
            }
            Action::VehicleRepair => {
                self.veh_dirt_level = 0.0;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleDirtLevel(0.0));
                if hook::enqueue(MainThreadCmd::VehicleRepairSilent) {
                    self.push_toast("Menyoo Vehicle", "LIVE Repair", "Repaired & washed vehicle on main thread!", Duration::from_secs(3), true);
                } else {
                    self.push_toast("Menyoo Vehicle", "Hook Off", "Enable Main-Thread Hook in RVA Inspector first.", Duration::from_secs(4), false);
                }
            }
            Action::FlipVehicleUpright => {
                if hook::enqueue(MainThreadCmd::FlipVehicleUpright) {
                    self.push_toast("Menyoo Vehicle", "Flip Upright", "Leveled vehicle upright onto road!", Duration::from_secs(3), true);
                }
            }
            Action::DeleteCurrentVehicle => {
                if hook::enqueue(MainThreadCmd::DeleteCurrentVehicle) {
                    self.push_toast("Menyoo Vehicle", "Deleted", "Removed vehicle via DestroyEntity!", Duration::from_secs(3), true);
                }
            }
            Action::ToggleVehicleEngine => {
                if hook::enqueue(MainThreadCmd::ToggleVehicleEngine) {
                    self.push_toast("Menyoo Vehicle", "Engine", "Toggled vehicle engine state!", Duration::from_secs(3), false);
                }
            }
            Action::VehicleDoorsAll(mode) => {
                let _ = hook::enqueue(MainThreadCmd::VehicleDoors { mode, door_idx: -1 });
                let lbl = match mode {
                    0 => "Opened all doors!",
                    1 => "Shut all doors!",
                    _ => "Popped all doors!",
                };
                self.push_toast("Vehicle Doors", "LIVE", lbl, Duration::from_secs(3), false);
            }
            Action::VehicleDoorSingle(mode, door_idx) => {
                let _ = hook::enqueue(MainThreadCmd::VehicleDoors { mode, door_idx });
            }
            Action::ToggleVehWeapons => {
                self.veh_weapons = !self.veh_weapons;
                self.sync_hook_loops();
                self.push_toast(
                    "Menyoo Vehicle",
                    "Vehicle Weapons",
                    if self.veh_weapons { "Vehicle Rockets ON — Press LMB / E / L3 while driving!" } else { "Vehicle Weapons OFF." },
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::AdjustVehPowerMult => {
                self.veh_power_mult = ((self.veh_power_mult + step_dir as f32 * 0.25) * 4.0).round() / 4.0;
                self.veh_power_mult = self.veh_power_mult.clamp(0.5, 10.0);
                self.sync_hook_loops();
            }
            Action::AdjustVehSecR => {
                self.veh_sec_rgb[0] = (self.veh_sec_rgb[0] as i32 + step_dir * 5).clamp(0, 255) as u8;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleSecondaryRgb(self.veh_sec_rgb));
            }
            Action::AdjustVehSecG => {
                self.veh_sec_rgb[1] = (self.veh_sec_rgb[1] as i32 + step_dir * 5).clamp(0, 255) as u8;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleSecondaryRgb(self.veh_sec_rgb));
            }
            Action::AdjustVehSecB => {
                self.veh_sec_rgb[2] = (self.veh_sec_rgb[2] as i32 + step_dir * 5).clamp(0, 255) as u8;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleSecondaryRgb(self.veh_sec_rgb));
            }
            Action::ApplyVehSecPreset(idx) => {
                if let Some((name, rgb)) = PRESET_COLOURS.get(idx) {
                    self.veh_sec_rgb = *rgb;
                    let _ = hook::enqueue(MainThreadCmd::SetVehicleSecondaryRgb(*rgb));
                    self.push_toast("Menyoo Customs", "Secondary Paint", &format!("Applied 2nd color: {name}"), Duration::from_secs(3), true);
                }
            }
            Action::ToggleVehNeon => {
                self.veh_neon_enabled = !self.veh_neon_enabled;
                self.veh_neon_channels = [self.veh_neon_enabled; 4];
                let _ = hook::enqueue(MainThreadCmd::SetVehicleNeonChannels(self.veh_neon_channels));
                if self.veh_neon_enabled {
                    let _ = hook::enqueue(MainThreadCmd::SetVehicleNeonRgb(self.veh_neon_rgb));
                }
                self.push_toast(
                    "Apex Customs",
                    "Underglow Neon",
                    if self.veh_neon_enabled { "All 4 neon underglow tubes ON!" } else { "Underglow neon OFF." },
                    Duration::from_secs(3),
                    self.veh_neon_enabled,
                );
            }
            Action::AdjustVehNeonR => {
                self.veh_neon_rgb[0] = (self.veh_neon_rgb[0] as i32 + step_dir * 5).clamp(0, 255) as u8;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleNeonRgb(self.veh_neon_rgb));
            }
            Action::AdjustVehNeonG => {
                self.veh_neon_rgb[1] = (self.veh_neon_rgb[1] as i32 + step_dir * 5).clamp(0, 255) as u8;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleNeonRgb(self.veh_neon_rgb));
            }
            Action::AdjustVehNeonB => {
                self.veh_neon_rgb[2] = (self.veh_neon_rgb[2] as i32 + step_dir * 5).clamp(0, 255) as u8;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleNeonRgb(self.veh_neon_rgb));
            }
            Action::ApplyVehNeonPreset(idx) => {
                if let Some((name, rgb)) = PRESET_COLOURS.get(idx) {
                    self.veh_neon_rgb = *rgb;
                    self.veh_neon_enabled = true;
                    let _ = hook::enqueue(MainThreadCmd::SetVehicleNeonEnabled(true));
                    let _ = hook::enqueue(MainThreadCmd::SetVehicleNeonRgb(*rgb));
                    self.push_toast("Apex Customs", "Neon Kit", &format!("Applied {name} underglow neon!"), Duration::from_secs(3), true);
                }
            }
            Action::AdjustVehDirtLevel => {
                self.veh_dirt_level = ((self.veh_dirt_level + step_dir as f32 * 0.1) * 10.0).round() / 10.0;
                self.veh_dirt_level = self.veh_dirt_level.clamp(0.0, 1.0);
                let _ = hook::enqueue(MainThreadCmd::SetVehicleDirtLevel(self.veh_dirt_level));
            }
            Action::AdjustVehModKit => {
                self.veh_mod_kit = ((self.veh_mod_kit as i32 + step_dir).rem_euclid(33)) as u32;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleModKit(self.veh_mod_kit));
            }
            Action::MaxUpgradeVehicle => {
                if self.veh_drift_mode {
                    self.push_toast("Apex Customs", "Unavailable", "Disable Drift before applying the custom grip upgrade.", Duration::from_secs(4), false);
                    return;
                }
                if !hook::enqueue(MainThreadCmd::MaxUpgradeVehicle) {
                    self.push_toast("Apex Customs", "Unavailable", "Main-thread hook unavailable or command queue full.", Duration::from_secs(4), false);
                    return;
                }
                self.veh_dirt_level = 0.0;
                self.veh_power_mult = self.veh_power_mult.max(2.0);
                self.veh_invincible = true;
                self.veh_bulletproof_tires = true;
                self.veh_grip_mult = 1.35;
                self.veh_gloss = 1.0;
                self.veh_fuel_rate = 0.0;
                self.veh_neon_enabled = true;
                self.veh_neon_channels = [true; 4];
                self.veh_mod_bits_mask |=
                    (1 << 23) | (1 << 24) | (1 << 25) | (1 << 26) | (1 << 27) | (1 << 28) | (1 << 29);
                self.sync_hook_loops();
                let _ = hook::enqueue(MainThreadCmd::SetVehicleGodMode(true));
                self.push_toast("Apex Customs", "Upgrade requested", "See Grip State and Protection State for tracked overrides.", Duration::from_secs(4), false);
            }
            Action::LoadSavedVehicle(idx) => {
                if hook::has_pending_spawn() || hook::vehicle_spawn_uncertain() || hook::saved_vehicle_effects_active() {
                    self.push_toast("Saved Vehicles", "Unavailable", "Finish the vehicle request or release previous saved effects first. Unresolved callbacks require a restart.", Duration::from_secs(5), false);
                    return;
                }
                let Some(name) = self.saved_vehicles.get(idx).cloned() else { return; };
                let Some(v) = trainer::load_custom_vehicle(&self.stuff_dir, &name) else {
                    self.push_toast("Saved Vehicles", "Invalid preset", "Could not read the file or validate its fields.", Duration::from_secs(4), false);
                    return;
                };
                let Some(build) = hook::SavedVehicleBuild::from_preset(&v) else {
                    self.push_toast("Saved Vehicles", "Invalid preset", "Invalid model, mask or tuning range.", Duration::from_secs(4), false);
                    return;
                };
                if (v.invincible || v.power_mult > 1.05 || v.fuel_rate != 1.0)
                    && (self.veh_invincible || self.veh_power_mult > 1.05 || self.veh_fuel_rate != 1.0)
                {
                    self.push_toast("Saved Vehicles", "Unavailable", "Reset manual Vehicle God Mode, Power and Fuel Burn Rate before loading scoped effects.", Duration::from_secs(5), false);
                    return;
                }
                // Do not change global toggles or slider values at submission.
                // All fields travel inside the one immutable spawn request.
                if hook::enqueue(MainThreadCmd::SpawnSavedVehicle {
                    build,
                    keep_prev: self.cfg.keep_spawned_vehicles,
                    warp_inside: self.cfg.spawn_inside_vehicle,
                }) {
                    self.push_toast("Saved Vehicles", "Queued", &format!("{} [{}]; see Saved Build State.", v.name, v.plate_text), Duration::from_secs(4), false);
                } else {
                    self.push_toast("Saved Vehicles", "Unavailable", "Main-thread hook unavailable or command queue full.", Duration::from_secs(4), false);
                }
            }
            Action::ReleaseSavedVehicleEffects => {
                if hook::has_pending_spawn() {
                    self.push_toast("Saved Vehicles", "Deferred", "Finish the pending spawn before releasing scoped effects.", Duration::from_secs(4), false);
                    return;
                }
                if hook::enqueue(MainThreadCmd::ReleaseSavedVehicleEffects) {
                    self.push_toast("Saved Vehicles", "Release queued", "Resume gameplay for original-value restoration.", Duration::from_secs(4), false);
                } else {
                    self.push_toast("Saved Vehicles", "Unavailable", "Main-thread hook unavailable or command queue full.", Duration::from_secs(4), false);
                }
            }
            Action::ToggleVehInvincible => {
                let next = !self.veh_invincible;
                if !hook::enqueue(MainThreadCmd::SetVehicleGodMode(next)) {
                    self.push_toast("Vehicle God Mode", "Unavailable", "Main-thread hook unavailable or command queue full.", Duration::from_secs(4), false);
                    return;
                }
                self.veh_invincible = next;
                self.sync_hook_loops();
                self.push_toast(
                    "",
                    "",
                    if self.veh_invincible {
                        "Vehicle God Mode requested; waiting for proof readback."
                    } else {
                        "Vehicle God Mode disabled; original owned proof bits will be restored."
                    },
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::ToggleVehAutoRepair => {
                self.veh_auto_repair = !self.veh_auto_repair;
                self.sync_hook_loops();
            }
            Action::ToggleVehRainbow => {
                self.veh_rainbow = !self.veh_rainbow;
                self.sync_hook_loops();
                self.push_toast(
                    "",
                    "",
                    if self.veh_rainbow {
                        "Rainbow Vehicle Paint ON — Live 30 Hz HSV shader cycle!"
                    } else {
                        "Rainbow Vehicle Paint OFF."
                    },
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::ToggleVehHornBoost => {
                self.veh_horn_boost = !self.veh_horn_boost;
                self.sync_hook_loops();
                self.push_toast(
                    "",
                    "",
                    if self.veh_horn_boost {
                        "Horn Boost ON — Hold E or L3 while driving to rocket boost!"
                    } else {
                        "Horn Boost OFF."
                    },
                    Duration::from_secs(4),
                    false,
                );
            }
            Action::ToggleVehFly => {
                self.veh_fly = !self.veh_fly;
                self.sync_hook_loops();
                self.push_toast(
                    "",
                    "",
                    if self.veh_fly {
                        "Vehicle Fly Mode ON — W/S thrust, Space/Ctrl altitude, Shift afterburner!"
                    } else {
                        "Vehicle Fly Mode OFF."
                    },
                    Duration::from_secs(4),
                    false,
                );
            }
            Action::AdjustVehCustomR => {
                self.veh_rainbow = false;
                self.veh_custom_rgb[0] = (self.veh_custom_rgb[0] as i32 + step_dir * 5).clamp(0, 255) as u8;
                self.sync_hook_loops();
                let _ = hook::enqueue(MainThreadCmd::SetVehicleCustomRgb(self.veh_custom_rgb));
            }
            Action::AdjustVehCustomG => {
                self.veh_rainbow = false;
                self.veh_custom_rgb[1] = (self.veh_custom_rgb[1] as i32 + step_dir * 5).clamp(0, 255) as u8;
                self.sync_hook_loops();
                let _ = hook::enqueue(MainThreadCmd::SetVehicleCustomRgb(self.veh_custom_rgb));
            }
            Action::AdjustVehCustomB => {
                self.veh_rainbow = false;
                self.veh_custom_rgb[2] = (self.veh_custom_rgb[2] as i32 + step_dir * 5).clamp(0, 255) as u8;
                self.sync_hook_loops();
                let _ = hook::enqueue(MainThreadCmd::SetVehicleCustomRgb(self.veh_custom_rgb));
            }
            Action::ApplyVehPaintPreset(idx) => {
                if let Some((name, rgb)) = PRESET_COLOURS.get(idx) {
                    self.veh_rainbow = false;
                    self.veh_custom_rgb = *rgb;
                    self.sync_hook_loops();
                    let _ = hook::enqueue(MainThreadCmd::SetVehicleCustomRgb(*rgb));
                    self.push_toast("Menyoo Customs", "LIVE Paint", &format!("Painted vehicle: {name}"), Duration::from_secs(3), true);
                }
            }
            Action::ToggleAutoDrive => {
                self.auto_drive = !self.auto_drive;
                self.sync_bridge();
                self.push_toast(
                    "Menyoo Vehicle",
                    "LIVE Cruise Control",
                    if self.auto_drive { "Auto-Drive RT Cruise ON" } else { "Auto-Drive RT Cruise OFF" },
                    Duration::from_secs(3),
                    false,
                );
            }

            // --- Teleport (Real Main-Thread `CEntity::SetMatrix` + `UpdateWorldPosition` — Zero Snap-Back!) ---
            Action::TeleportForward => {
                match hook::request_forward_teleport() {
                    Ok(()) => self.push_toast("Menyoo Teleport", "Forward Pending", "Resolving live player or vehicle and verifying +5m warp.", Duration::from_secs(3), false),
                    Err(reason) => self.push_toast("Menyoo Teleport", "Forward Failed", reason, Duration::from_secs(4), false),
                }
            }
            Action::TeleportWaypoint => {
                if BRIDGE.title_image_base.load(Ordering::Relaxed) == 0 {
                    self.push_toast("Menyoo Teleport", "Preview Mode", "Launch game & drop a map waypoint to warp live.", Duration::from_secs(3), false);
                } else {
                    match hook::request_waypoint_teleport() {
                        Ok(()) => self.push_toast("Menyoo Teleport", "Waypoint Pending", "Waiting for the game thread and target position verification.", Duration::from_secs(4), false),
                        Err(reason) => self.push_toast("Menyoo Teleport", "Waypoint", reason, Duration::from_secs(4), false),
                    }
                }
            }
            Action::TeleportNearestVehicle => {
                if hook::enqueue(MainThreadCmd::TeleportIntoNearestVehicle) {
                    self.push_toast("Menyoo Teleport", "Nearest Vehicle", "Queued nearest-vehicle entry request.", Duration::from_secs(3), true);
                } else {
                    self.push_toast("Menyoo Teleport", "Hook Off", "Enable Main-Thread Hook in RVA Inspector first.", Duration::from_secs(4), false);
                }
            }
            Action::TeleportPreset(idx) => {
                if let Some((name, c)) = METRO_LOCATIONS.get(idx) {
                    self.custom_coords = *c;
                    let res = if hook::enqueue(MainThreadCmd::Teleport(*c)) {
                        Ok(())
                    } else {
                        Err("Main-thread hook unavailable or command queue full.")
                    };
                    match res {
                        Ok(()) => self.push_toast("Menyoo Teleport", "Warp Pending", &format!("Requested -> {name}"), Duration::from_secs(3), true),
                        Err(e) => self.push_toast("Menyoo Teleport", name, e, Duration::from_secs(3), false),
                    }
                }
            }
            Action::AdjustCoordX => self.custom_coords[0] += step_dir as f32 * 10.0,
            Action::AdjustCoordY => self.custom_coords[1] += step_dir as f32 * 10.0,
            Action::AdjustCoordZ => self.custom_coords[2] += step_dir as f32 * 5.0,
            Action::GrabLiveCoords => {
                if let Some(pos) = self.world.player_xyz {
                    self.custom_coords = pos;
                    self.push_toast(
                        "Menyoo Teleport",
                        "Live Coordinates",
                        &format!("Grabbed {:.1}, {:.1}, {:.1}", pos[0], pos[1], pos[2]),
                        Duration::from_secs(3),
                        false,
                    );
                } else {
                    sound::play(MenuSound::Error);
                    self.push_toast("Menyoo Teleport", "Live Coordinates", "No live player ped pointer yet.", Duration::from_secs(3), false);
                }
            }
            Action::ApplyCustomCoords => {
                let res = if hook::enqueue(MainThreadCmd::Teleport(self.custom_coords)) {
                    Ok(())
                } else {
                    Err("Main-thread hook unavailable or command queue full.")
                };
                match res {
                    Ok(()) => self.push_toast(
                        "Menyoo Teleport",
                        "Warp Pending",
                        &format!(
                            "Requested {:.1}, {:.1}, {:.1}",
                            self.custom_coords[0], self.custom_coords[1], self.custom_coords[2]
                        ),
                        Duration::from_secs(3),
                        true,
                    ),
                    Err(e) => self.push_toast("Menyoo Teleport", "Status", e, Duration::from_secs(3), false),
                }
            }
            Action::SaveFavouriteCoord => {
                let idx = self.favourite_coords.len() + 1;
                self.favourite_coords.push(SavedCoord {
                    name: format!("Saved Spot #{idx}"),
                    coords: self.custom_coords,
                });
                let _ = trainer::save_favourites(&self.stuff_dir, &self.favourite_coords);
                self.push_toast("Menyoo Teleport", "Favourites.ini", "Saved spot to menyooStuff/Favourites.ini.", Duration::from_secs(3), true);
            }
            Action::ApplyFavouriteCoord(idx) => {
                if let Some(fav) = self.favourite_coords.get(idx).cloned() {
                    self.custom_coords = fav.coords;
                    let res = if hook::enqueue(MainThreadCmd::Teleport(fav.coords)) {
                        Ok(())
                    } else {
                        Err("Main-thread hook unavailable or command queue full.")
                    };
                    match res {
                        Ok(()) => self.push_toast("Menyoo Teleport", "Warp Pending", &format!("Requested -> {}", fav.name), Duration::from_secs(3), true),
                        Err(e) => self.push_toast("Menyoo Teleport", &fav.name, e, Duration::from_secs(3), false),
                    }
                }
            }

            // --- Weapon (Schema v6.0 LIVE!) ---
            Action::GiveTacticalLoadout => {
                if self.live_weapons.is_empty() {
                    self.rescan_live_weapons(false, false);
                }
                let firearms = trainer::select_balanced_loadout(&self.live_weapons, 12);
                if !firearms.is_empty() && hook::enqueue_give_weapon_list(&firearms) {
                    self.push_toast(
                        "Armory",
                        "Balanced Loadout",
                        &format!(
                            "Granting {} balanced multi-class weapons + max ammo into Player's wheel!",
                            firearms.len()
                        ),
                        Duration::from_secs(4),
                        true,
                    );
                } else {
                    self.push_toast(
                        "Weapon Options",
                        "Status",
                        "Launch Story Mode & enable Main-Thread Hook first.",
                        Duration::from_secs(4),
                        false,
                    );
                }
            }
            Action::RemoveAllWeapons => {
                if hook::enqueue(MainThreadCmd::RemoveAllWeapons) {
                    self.push_toast("Armory", "Arsenal Cleared", "Removed all weapons via RemoveAllPedWeapons!", Duration::from_secs(3), true);
                } else {
                    self.push_toast("Weapon Options", "Hook Off", "Enable Main-Thread Hook in RVA Inspector first.", Duration::from_secs(4), false);
                }
            }
            Action::RefillAllAmmo => {
                if hook::enqueue(MainThreadCmd::RefillAllAmmo) {
                    self.push_toast("Armory", "Ammo Refilled", "Topped up active clip & carried reserve ammo!", Duration::from_secs(3), true);
                } else {
                    self.push_toast("Weapon Options", "Hook Off", "Enable Main-Thread Hook in RVA Inspector first.", Duration::from_secs(4), false);
                }
            }
            Action::CycleWeaponCategory => {
                self.wep_category_idx = ((self.wep_category_idx as i32 + step_dir)
                    .rem_euclid(WEAPON_CATEGORIES.len() as i32)) as usize;
                self.clamp_selection(true);
            }
            Action::ClearWeaponSearch => {
                self.weapon_search.clear();
                self.current_op = 0;
                self.clamp_selection(true);
            }
            Action::CycleFunGunMode => {
                self.fun_gun_mode = ((self.fun_gun_mode as i32 + step_dir)
                    .rem_euclid(FUN_GUN_MODES.len() as i32)) as usize;
                self.sync_hook_loops();
                self.push_toast(
                    "Fun Guns",
                    FUN_GUN_MODES[self.fun_gun_mode],
                    if self.fun_gun_mode == 0 {
                        "Fun Gun mode disabled."
                    } else {
                        "Close menu & left-click to fire Fun Gun!"
                    },
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::GiveAllWeapons => {
                self.execute(Action::GiveTacticalLoadout, 0);
            }
            Action::ScanLiveWeapons => {
                self.rescan_live_weapons(false, false);
                self.current_op = 0;
                self.clamp_selection(true);
            }
            Action::GiveLiveWeapon(idx) => {
                if let Some(w) = self.live_weapons.get(idx).cloned() {
                    if hook::enqueue(MainThreadCmd::GiveWeapon {
                        hash32: w.hash32,
                        award_hash32: w.award_hash32,
                        ammo_award_hash32: w.ammo_award_hash32,
                        equip: true,
                    }) {
                        self.push_toast("Armory", "Equipped", &format!("Gave {} (0x{:08X})!", w.name, w.hash32), Duration::from_secs(3), true);
                    } else {
                        self.push_toast("Weapon Options", "Hook Off", "Enable Main-Thread Hook in RVA Inspector first.", Duration::from_secs(4), false);
                    }
                }
            }
            Action::ToggleInfAmmo => {
                let next = !self.wep_inf_ammo;
                if !hook::enqueue(MainThreadCmd::SetWeaponInfAmmo(next)) {
                    self.push_toast("Armory", "Unavailable", "Main-thread hook unavailable or command queue full.", Duration::from_secs(4), false);
                    return;
                }
                self.wep_inf_ammo = next;
                self.sync_hook_loops();
                self.push_toast(
                    "",
                    "",
                    if self.wep_inf_ammo {
                        "Infinite Ammo requested; see Armory State."
                    } else {
                        "Infinite Ammo released; original tracked weapon bits will be restored."
                    },
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::ToggleNoReload => {
                let next = !self.wep_no_reload;
                if !hook::enqueue(MainThreadCmd::SetWeaponNoReload(next)) {
                    self.push_toast("Armory", "Unavailable", "Main-thread hook unavailable or command queue full.", Duration::from_secs(4), false);
                    return;
                }
                self.wep_no_reload = next;
                self.sync_hook_loops();
                self.push_toast(
                    "",
                    "",
                    if self.wep_no_reload {
                        "No Reload requested; see Armory State."
                    } else {
                        "No Reload released; original tracked ammo bit will be restored."
                    },
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::ToggleExplosiveBullets => {
                self.wep_explosive = !self.wep_explosive;
                self.sync_hook_loops();
                self.push_toast(
                    "",
                    "",
                    if self.wep_explosive {
                        "Explosive Ammo ON — Native PLAYER_RESET_FLAG_EXPLOSIVE_AMMO_ON!"
                    } else {
                        "Explosive Ammo OFF."
                    },
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::ToggleFireAmmo => {
                self.wep_fire = !self.wep_fire;
                self.sync_hook_loops();
                self.push_toast(
                    "",
                    "",
                    if self.wep_fire {
                        "Fire Ammo ON — Native PLAYER_RESET_FLAG_FIRE_AMMO_ON!"
                    } else {
                        "Fire Ammo OFF."
                    },
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::ToggleExplosiveMelee => {
                self.wep_explosive_melee = !self.wep_explosive_melee;
                self.sync_hook_loops();
                self.push_toast(
                    "",
                    "",
                    if self.wep_explosive_melee {
                        "Explosive Melee ON — Native PLAYER_RESET_FLAG_EXPLOSIVE_MELEE_ON!"
                    } else {
                        "Explosive Melee OFF."
                    },
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::ToggleOneHitKill => {
                if !self.wep_one_hit && (!hook::is_installed() || self.rvas.fn_get_ped_damage_comp == 0) {
                    self.push_toast("Weapon Damage", "Unavailable", "Main-thread hook and damage component getter required.", Duration::from_secs(4), false);
                    return;
                }
                self.wep_one_hit = !self.wep_one_hit;
                self.sync_hook_loops();
                let _ = hook::enqueue(MainThreadCmd::SetDamageMult);
                self.push_toast(
                    "",
                    "",
                    if self.wep_one_hit {
                        "100x damage requested; see Damage State."
                    } else {
                        "100x override released; slider request or original values will apply."
                    },
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::AdjustWeaponDamage => {
                let next = (((self.wep_damage_mult + step_dir as f32 * 0.5) * 2.0).round() / 2.0).clamp(1.0, 10.0);
                if next != 1.0 && (!hook::is_installed() || self.rvas.fn_get_ped_damage_comp == 0) {
                    self.push_toast("Weapon Damage", "Unavailable", "Main-thread hook and damage component getter required.", Duration::from_secs(4), false);
                    return;
                }
                self.wep_damage_mult = next;
                self.sync_hook_loops();
                let _ = hook::enqueue(MainThreadCmd::SetDamageMult);
            }
            Action::ToggleRapidFire => {
                self.rapid_fire = !self.rapid_fire;
                self.sync_bridge();
                self.push_toast(
                    "Menyoo Weapons",
                    "LIVE Rapid-Fire",
                    if self.rapid_fire { "Trigger Rapid-Fire ON" } else { "Trigger Rapid-Fire OFF" },
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::AdjustRapidFireHz => {
                let next = (self.rapid_fire_hz as i32 + step_dir).clamp(4, 25) as u32;
                self.rapid_fire_hz = next;
                self.sync_bridge();
            }

            // --- LIVE Weather & Lighting (`ambient.rs`) ---
            Action::ApplyLightingPreset(idx) => {
                if let Some(p) = LIGHTING_PRESETS.get(idx) {
                    self.ambient_level = p.level;
                    self.ambient_tint = [
                        (p.tint[0] * 255.0).round() as u8,
                        (p.tint[1] * 255.0).round() as u8,
                        (p.tint[2] * 255.0).round() as u8,
                    ];
                    self.ssao_strength = p.ssao_strength;
                    self.ssao_radius = p.ssao_radius;
                    self.ambient_hemi = p.hemi;
                    self.emp_blackout = false;
                    self.active_lighting_preset = Some(idx);
                    BRIDGE.ambient_override.store(true, Ordering::Release);
                    self.sync_bridge();
                    self.push_toast("Menyoo Lighting", "LIVE Applied", p.name, Duration::from_secs(3), false);
                }
            }
            Action::AdjustAmbientLevel => {
                self.ambient_level = ((self.ambient_level + step_dir as f32 * 0.02) * 50.0).round() / 50.0;
                self.ambient_level = self.ambient_level.clamp(0.0, 1.50);
                self.active_lighting_preset = None;
                BRIDGE.ambient_override.store(true, Ordering::Release);
                self.sync_bridge();
            }
            Action::AdjustAmbientR => {
                self.ambient_tint[0] = (self.ambient_tint[0] as i32 + step_dir * 5).clamp(0, 255) as u8;
                self.active_lighting_preset = None;
                BRIDGE.ambient_override.store(true, Ordering::Release);
                self.sync_bridge();
            }
            Action::AdjustAmbientG => {
                self.ambient_tint[1] = (self.ambient_tint[1] as i32 + step_dir * 5).clamp(0, 255) as u8;
                self.active_lighting_preset = None;
                BRIDGE.ambient_override.store(true, Ordering::Release);
                self.sync_bridge();
            }
            Action::AdjustAmbientB => {
                self.ambient_tint[2] = (self.ambient_tint[2] as i32 + step_dir * 5).clamp(0, 255) as u8;
                self.active_lighting_preset = None;
                BRIDGE.ambient_override.store(true, Ordering::Release);
                self.sync_bridge();
            }
            Action::ApplyAmbientTintPreset(idx) => {
                if let Some((name, rgb)) = PRESET_COLOURS.get(idx) {
                    self.ambient_tint = *rgb;
                    self.active_lighting_preset = None;
                    BRIDGE.ambient_override.store(true, Ordering::Release);
                    self.sync_bridge();
                    self.push_toast("Menyoo Lighting", "Sky Tint", name, Duration::from_secs(2), false);
                }
            }
            Action::AdjustSsaoStrength => {
                self.ssao_strength = ((self.ssao_strength + step_dir as f32 * 0.05) * 20.0).round() / 20.0;
                self.ssao_strength = self.ssao_strength.clamp(0.0, 2.50);
                BRIDGE.ambient_override.store(true, Ordering::Release);
                self.sync_bridge();
            }
            Action::AdjustSsaoRadius => {
                self.ssao_radius = ((self.ssao_radius + step_dir as f32 * 0.05) * 20.0).round() / 20.0;
                self.ssao_radius = self.ssao_radius.clamp(0.10, 3.00);
                BRIDGE.ambient_override.store(true, Ordering::Release);
                self.sync_bridge();
            }
            Action::ToggleAmbientHemi => {
                self.ambient_hemi = !self.ambient_hemi;
                BRIDGE.ambient_override.store(true, Ordering::Release);
                self.sync_bridge();
            }
            Action::ToggleEmpBlackout => {
                self.emp_blackout = !self.emp_blackout;
                BRIDGE.ambient_override.store(true, Ordering::Release);
                self.sync_bridge();
                self.push_toast(
                    "Menyoo World",
                    "EMP Blackout",
                    if self.emp_blackout { "Indirect GI Blackout ON" } else { "Indirect GI Restored" },
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::ResetLighting => {
                self.execute(Action::ApplyLightingPreset(0), 0);
            }
            Action::ScanLiveWeathers => {
                self.rescan_live_weathers(false);
            }
            Action::ApplyLiveWeather(idx) => {
                if let Some(w) = self.live_weathers.get(idx).cloned() {
                    self.engine_weather_id = w.id;
                    if hook::enqueue(MainThreadCmd::ForceWeather {
                        prev: w.id,
                        next: w.id,
                        interp: 0.0,
                        lock: self.engine_weather_locked,
                    }) {
                        self.push_toast("Menyoo Weather", "LIVE Weather", &format!("Set weather: {}", w.name), Duration::from_secs(3), true);
                    } else {
                        let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
                        let _ = trainer::direct_set_weather(base, &self.rvas, w.id, self.engine_weather_locked);
                    }
                }
            }
            Action::AdjustEngineWeatherId => {
                let count = (self.live_weathers.len() as i32).max(16);
                self.engine_weather_id = (self.engine_weather_id + step_dir).rem_euclid(count);
            }
            Action::ToggleEngineWeatherLock => {
                self.engine_weather_locked = !self.engine_weather_locked;
                let _ = hook::enqueue(MainThreadCmd::ForceWeather {
                    prev: self.engine_weather_id,
                    next: self.engine_weather_id,
                    interp: 0.0,
                    lock: self.engine_weather_locked,
                });
                self.push_toast(
                    "Weather & Sky",
                    if self.engine_weather_locked { "Lock ON" } else { "Lock OFF" },
                    if self.engine_weather_locked {
                        "Froze g_Weather transitions at current weather!"
                    } else {
                        "Unlocked dynamic weather transitions."
                    },
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::ApplyEngineWeatherNow => {
                if hook::enqueue(MainThreadCmd::ForceWeather {
                    prev: self.engine_weather_id,
                    next: self.engine_weather_id,
                    interp: 0.0,
                    lock: self.engine_weather_locked,
                }) {
                    self.push_toast(
                        "Menyoo Weather",
                        "LIVE ForceWeather",
                        &format!("Queued weather #{} (lock={}) on main thread.", self.engine_weather_id, self.engine_weather_locked),
                        Duration::from_secs(3),
                        true,
                    );
                } else {
                    let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
                    match trainer::direct_set_weather(base, &self.rvas, self.engine_weather_id, self.engine_weather_locked) {
                        Ok(()) => self.push_toast(
                            "Menyoo Weather",
                            "LIVE Direct Weather",
                            &format!("Applied weather #{} (lock={})", self.engine_weather_id, self.engine_weather_locked),
                            Duration::from_secs(3),
                            true,
                        ),
                        Err(e) => self.push_toast("Menyoo Weather", "Status", e, Duration::from_secs(3), false),
                    }
                }
            }
            Action::CycleEngineWeatherLive => {
                if hook::enqueue(MainThreadCmd::CycleWeather) {
                    self.push_toast("Menyoo Weather", "LIVE Cheat #6", "Cycled engine weather on main thread!", Duration::from_secs(3), true);
                } else {
                    self.push_toast("Menyoo Weather", "Hook Off", "Enable Main-Thread Hook in RVA Inspector first.", Duration::from_secs(4), false);
                }
            }

            // --- LIVE World Clock (`CClock`) & LIVE QPC Game Speed / Bullet Time ---
            Action::AdjustTimeHour => {
                self.time_sync_system = false;
                self.time_hour = (self.time_hour + step_dir).rem_euclid(24);
                self.push_live_clock_time(self.time_hour, self.time_minute, 0);
            }
            Action::AdjustTimeMinute => {
                self.time_sync_system = false;
                self.time_minute = (self.time_minute + step_dir * 5).rem_euclid(60);
                self.push_live_clock_time(self.time_hour, self.time_minute, 0);
            }
            Action::ApplyTimePreset(h, m) => {
                self.time_sync_system = false;
                self.time_hour = h.rem_euclid(24);
                self.time_minute = m.rem_euclid(60);
                self.push_live_clock_time(self.time_hour, self.time_minute, 0);
                self.push_toast("", "", &format!("World clock set to {:02}:{:02}.", self.time_hour, self.time_minute), Duration::from_secs(3), false);
            }
            Action::CycleDayCycleSpeed => {
                const MS_PER_MIN: &[u32] = &[5000, 15000, 60000, 1000, 150];
                self.clock_speed_idx = ((self.clock_speed_idx as i32 + step_dir)
                    .rem_euclid(MS_PER_MIN.len() as i32)) as usize;
                let ms = MS_PER_MIN[self.clock_speed_idx];
                let _ = hook::enqueue(MainThreadCmd::SetClockMsPerMinute(ms));
            }
            Action::TogglePauseClock => {
                self.time_paused = !self.time_paused;
                if !hook::enqueue(MainThreadCmd::SetClockPaused(self.time_paused)) && !hook::is_installed() {
                    let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
                    let _ = trainer::direct_set_clock_paused(base, &self.rvas, self.time_paused);
                }
                self.push_toast(
                    "",
                    "",
                    if self.time_paused { "World clock paused." } else { "World clock resumed." },
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::ToggleSyncClock => {
                self.time_sync_system = !self.time_sync_system;
                if self.time_sync_system {
                    let (h, m, s) = local_hms();
                    self.time_hour = h;
                    self.time_minute = m;
                    self.last_clock_sync = Instant::now();
                    self.push_live_clock_time(h, m, s);
                    self.push_toast("", "", &format!("Synced Metro sky to local time ({h:02}:{m:02})."), Duration::from_secs(3), false);
                }
            }
            Action::AdjustGameSpeed => {
                self.timescale = ((self.timescale + step_dir as f32 * 0.05) * 20.0).round() / 20.0;
                self.timescale = self.timescale.clamp(0.15, 3.00);
                self.sync_bridge();
            }
            Action::ToggleBulletTimeOnAim => {
                self.bullet_time_on_aim = !self.bullet_time_on_aim;
                self.sync_bridge();
                self.push_toast(
                    "Menyoo Time",
                    "LIVE Bullet Time",
                    if self.bullet_time_on_aim {
                        "Bullet Time on Aim (LT / RMB) ON"
                    } else {
                        "Bullet Time on Aim OFF"
                    },
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::AdjustBulletTimeScale => {
                self.bullet_time_scale =
                    ((self.bullet_time_scale + step_dir as f32 * 0.05) * 20.0).round() / 20.0;
                self.bullet_time_scale = self.bullet_time_scale.clamp(0.15, 0.75);
                self.sync_bridge();
            }
            Action::ResetGameSpeed => {
                self.timescale = 1.0;
                self.bullet_time_on_aim = false;
                self.sync_bridge();
                self.push_toast("Menyoo Time", "LIVE Game Speed", "Restored 1.00x real-time speed.", Duration::from_secs(3), false);
            }

            // --- Object Spooner (Schema v5 LIVE!) ---
            Action::ToggleSpoonerMode => {
                self.spooner_mode = !self.spooner_mode;
                self.sync_hook_loops();
                self.sync_bridge();
                self.push_toast(
                    "Object Spooner",
                    if self.spooner_mode { "LIVE ON" } else { "OFF" },
                    if self.spooner_mode {
                        "Spooner HUD active! Close menu: IJKL Move, UO Height, NM Yaw, DEL Delete."
                    } else {
                        "Spooner HUD & hotkeys disabled."
                    },
                    Duration::from_secs(5),
                    self.spooner_mode,
                );
            }
            Action::ScanLiveProps => {
                self.rescan_live_props(false);
                self.current_op = 0;
                self.clamp_selection(true);
            }
            Action::ClearPropSearch => {
                self.prop_search.clear();
                self.current_op = 0;
                self.clamp_selection(true);
            }
            Action::SpoonerTrackLastVehicle => {
                if hook::enqueue(MainThreadCmd::SpoonerTrackLastVehicle) {
                    self.push_toast("Object Spooner", "Vehicle Added", "Added current/last vehicle to Spooner!", Duration::from_secs(3), true);
                }
            }
            Action::SpoonerRotatePitch => {
                let _ = hook::enqueue(MainThreadCmd::SpoonerRotate3D {
                    dpitch_deg: step_dir as f32 * 15.0,
                    droll_deg: 0.0,
                    dyaw_deg: 0.0,
                });
            }
            Action::SpoonerRotateRoll => {
                let _ = hook::enqueue(MainThreadCmd::SpoonerRotate3D {
                    dpitch_deg: 0.0,
                    droll_deg: step_dir as f32 * 15.0,
                    dyaw_deg: 0.0,
                });
            }
            Action::SpoonerCloneSelected => {
                if hook::enqueue(MainThreadCmd::SpoonerCloneSelected) {
                    self.push_toast("Object Spooner", "Cloned", "Duplicated selected entity!", Duration::from_secs(3), true);
                }
            }
            Action::SpoonerToggleAttach => {
                let _ = hook::enqueue(MainThreadCmd::SpoonerToggleAttachPlayer);
                self.sync_hook_loops();
            }
            Action::LoadSpoonerScene(idx) => {
                if let Some(name) = self.spooner_scenes.get(idx).cloned() {
                    let result = trainer::load_spooner_scene(&self.stuff_dir,&name)
                        .ok_or("Saved scene could not be read.")
                        .and_then(hook::request_spooner_scene);
                    match result {
                        Ok(()) => self.push_toast("Object Spooner", "Scene Queued",
                            "Loading props sequentially; see Scene Load status.", Duration::from_secs(4), false),
                        Err(reason) => self.push_toast("Object Spooner", "Scene Unavailable",
                            reason, Duration::from_secs(5), false),
                    }
                }
            }
            Action::ToggleMoonGravity => {
                self.moon_gravity = !self.moon_gravity;
                self.world_gravity = if self.moon_gravity { 0.25 } else { 1.0 };
                let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
                if !hook::enqueue(MainThreadCmd::SetWorldGravity(self.world_gravity)) && !hook::is_installed() {
                    let _ = trainer::direct_set_world_gravity(base, &self.rvas, self.world_gravity);
                }
                self.push_toast(
                    "World Physics",
                    if self.moon_gravity { "Moon Gravity ON" } else { "Earth Gravity" },
                    &format!("Gravity scale = {:.2}x", self.world_gravity),
                    Duration::from_secs(3),
                    true,
                );
            }
            Action::AdjustWorldGravity => {
                self.world_gravity = ((self.world_gravity + step_dir as f32 * 0.10) * 10.0).round() / 10.0;
                self.world_gravity = self.world_gravity.clamp(0.05, 2.50);
                self.moon_gravity = self.world_gravity < 0.5;
                let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
                if !hook::enqueue(MainThreadCmd::SetWorldGravity(self.world_gravity)) && !hook::is_installed() {
                    let _ = trainer::direct_set_world_gravity(base, &self.rvas, self.world_gravity);
                }
            }
            Action::ResetWorldGravity => {
                self.moon_gravity = false;
                self.world_gravity = 1.0;
                let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
                if !hook::enqueue(MainThreadCmd::SetWorldGravity(1.0)) && !hook::is_installed() {
                    let _ = trainer::direct_set_world_gravity(base, &self.rvas, 1.0);
                }
                self.push_toast("World Physics", "Gravity Reset", "Restored 1.00x Earth gravity (9.8 m/s^2).", Duration::from_secs(3), false);
            }
            Action::ClearNearbyVehicles => {
                if hook::enqueue(MainThreadCmd::ClearArea { vehicles: true, peds: false, props: false, radius: 80.0 }) {
                    self.push_toast("Clear Area", "Vehicles Cleared", "Cleared nearby NPC vehicles within 80m!", Duration::from_secs(3), true);
                }
            }
            Action::ClearNearbyPeds => {
                if hook::enqueue(MainThreadCmd::ClearArea { vehicles: false, peds: true, props: false, radius: 80.0 }) {
                    self.push_toast("Clear Area", "Peds Cleared", "Cleared nearby NPC peds within 80m!", Duration::from_secs(3), true);
                }
            }
            Action::ClearNearbyProps => {
                if hook::enqueue(MainThreadCmd::ClearArea { vehicles: false, peds: false, props: true, radius: 50.0 }) {
                    self.push_toast("Clear Area", "Props Cleared", "Cleared nearby dynamic props within 50m!", Duration::from_secs(3), true);
                }
            }
            Action::ClearAreaAll => {
                if hook::enqueue(MainThreadCmd::ClearArea { vehicles: true, peds: true, props: true, radius: 80.0 }) {
                    self.push_toast("Clear Area", "Area Cleared", "Cleared nearby NPC vehicles, peds & props!", Duration::from_secs(3), true);
                }
            }
            Action::ExplodeNearbyVehicles => {
                if hook::enqueue(MainThreadCmd::ExplodeNearbyVehicles { radius: 65.0 }) {
                    self.push_toast("World Chaos", "BOOM!", "Exploded nearby NPC vehicles within 65m!", Duration::from_secs(3), true);
                }
            }
            Action::LaunchNearbyPeds => {
                if hook::enqueue(MainThreadCmd::LaunchNearbyPeds { radius: 45.0 }) {
                    self.push_toast("World Chaos", "Launch!", "Launched nearby Sandbox NPCs skyward!", Duration::from_secs(3), true);
                }
            }
            Action::SpoonerSpawn(idx) => {
                if let Some(p) = self.live_props.get(idx).cloned() {
                    self.execute(Action::SpoonerSpawnLiveProp(idx), 0);
                    let _ = p;
                } else {
                    self.rescan_live_props(false);
                }
            }
            Action::SpoonerSpawnLiveProp(idx) => {
                if let Some(p) = self.live_props.get(idx).cloned() {
                    if hook::enqueue(MainThreadCmd::SpoonerSpawnProp {
                        hash64: p.hash64,
                        dynamic: self.spooner_dynamic,
                        invincible: self.spooner_invincible,
                    }) {
                        self.push_toast(
                            "Object Spooner",
                            "Streaming Prop",
                            &format!("Placing {} (0x{:016X}) 3.8m ahead!", p.name, p.hash64),
                            Duration::from_secs(3),
                            true,
                        );
                    } else {
                        self.push_toast("Object Spooner", "Hook Off", "Enable Main-Thread Hook in RVA Inspector first.", Duration::from_secs(4), false);
                    }
                }
            }
            Action::SpoonerGrabNearest => {
                if hook::enqueue(MainThreadCmd::SpoonerGrabNearest) {
                    self.push_toast("Object Spooner", "Grab Prop", "Selected nearest live CObject* from g_ObjectPool.", Duration::from_secs(3), false);
                } else {
                    self.push_toast("Object Spooner", "Hook Off", "Enable Main-Thread Hook in RVA Inspector first.", Duration::from_secs(4), false);
                }
            }
            Action::SpoonerGrabAimed => {
                if hook::enqueue(MainThreadCmd::SpoonerGrabAimed) {
                    self.push_toast("Object Spooner", "Crosshair Picker", "Picked aimed entity along 3D camera ray!", Duration::from_secs(3), true);
                } else {
                    self.push_toast("Object Spooner", "Hook Off", "Enable Main-Thread Hook in RVA Inspector first.", Duration::from_secs(4), false);
                }
            }
            Action::SpoonerSelectProp => {
                let _ = hook::enqueue(MainThreadCmd::SpoonerSelectDelta(step_dir));
            }
            Action::SpoonerNudgeX => {
                let _ = hook::enqueue(MainThreadCmd::SpoonerNudge { dx: step_dir as f32 * 0.5, dy: 0.0, dz: 0.0, dyaw_deg: 0.0 });
            }
            Action::SpoonerNudgeY => {
                let _ = hook::enqueue(MainThreadCmd::SpoonerNudge { dx: 0.0, dy: step_dir as f32 * 0.5, dz: 0.0, dyaw_deg: 0.0 });
            }
            Action::SpoonerNudgeZ => {
                let _ = hook::enqueue(MainThreadCmd::SpoonerNudge { dx: 0.0, dy: 0.0, dz: step_dir as f32 * 0.5, dyaw_deg: 0.0 });
            }
            Action::SpoonerRotateYaw => {
                let _ = hook::enqueue(MainThreadCmd::SpoonerNudge { dx: 0.0, dy: 0.0, dz: 0.0, dyaw_deg: step_dir as f32 * 15.0 });
            }
            Action::SpoonerToggleFreeze => {
                let _ = hook::enqueue(MainThreadCmd::SpoonerToggleFreeze);
            }
            Action::SpoonerToggleGod => {
                let _ = hook::enqueue(MainThreadCmd::SpoonerToggleGod);
            }
            Action::SpoonerDeleteSelected => {
                if hook::enqueue(MainThreadCmd::SpoonerDeleteSelected) {
                    self.push_toast("Object Spooner", "Deleted", "Removed selected prop via DestroyEntity.", Duration::from_secs(3), false);
                }
            }
            Action::SpoonerClearAll => {
                if hook::enqueue(MainThreadCmd::SpoonerClearAll) {
                    self.push_toast("Object Spooner", "Cleared", "Deleted all spawned Spooner props.", Duration::from_secs(3), true);
                }
            }
            Action::ToggleSpoonerDynamic => self.spooner_dynamic = !self.spooner_dynamic,
            Action::ToggleSpoonerInvincible => self.spooner_invincible = !self.spooner_invincible,
            Action::ToggleSpoonerBox => self.spooner_box = !self.spooner_box,
            Action::TriggerExplosionAhead => {
                let (tag, name) = EXPLOSION_TAGS[self.explosion_tag_idx % EXPLOSION_TAGS.len()];
                if hook::enqueue(MainThreadCmd::SpawnExplosionAhead { tag }) {
                    self.push_toast("Menyoo World", "BOOM!", &format!("Detonated {name} 16m ahead via AddExplosion!"), Duration::from_secs(3), true);
                } else {
                    self.push_toast("Menyoo World", "Hook Off", "Enable Main-Thread Hook in RVA Inspector first.", Duration::from_secs(4), false);
                }
            }

            // --- LIVE Vision Hax / HUD / Engine ---
            Action::SelectVisionPreset(idx) => {
                self.cfg.vision_preset = idx.min(VISION_PRESETS.len() - 1);
                self.sync_bridge();
                let name = VISION_PRESETS[self.cfg.vision_preset].0;
                self.push_toast("Vision Hax", "LIVE Filter", name, Duration::from_secs(3), false);
            }
            Action::AdjustVisionStrength => {
                self.cfg.vision_strength = ((self.cfg.vision_strength + step_dir as f32 * 0.05) * 20.0).round() / 20.0;
                self.cfg.vision_strength = self.cfg.vision_strength.clamp(0.10, 1.00);
                self.sync_bridge();
            }
            Action::AdjustVisionExposure => {
                self.cfg.vision_exposure = ((self.cfg.vision_exposure + step_dir as f32 * 0.05) * 20.0).round() / 20.0;
                self.cfg.vision_exposure = self.cfg.vision_exposure.clamp(-1.00, 1.50);
                self.sync_bridge();
            }
            Action::AdjustVisionContrast => {
                self.cfg.vision_contrast = ((self.cfg.vision_contrast + step_dir as f32 * 0.05) * 20.0).round() / 20.0;
                self.cfg.vision_contrast = self.cfg.vision_contrast.clamp(0.50, 2.00);
                self.sync_bridge();
            }
            Action::AdjustVisionSaturation => {
                self.cfg.vision_saturation = ((self.cfg.vision_saturation + step_dir as f32 * 0.05) * 20.0).round() / 20.0;
                self.cfg.vision_saturation = self.cfg.vision_saturation.clamp(0.00, 2.00);
                self.sync_bridge();
            }
            Action::ResetVisionGrading => {
                self.cfg.vision_preset = 0;
                self.cfg.vision_strength = 0.75;
                self.cfg.vision_exposure = 0.0;
                self.cfg.vision_contrast = 1.0;
                self.cfg.vision_saturation = 1.0;
                self.sync_bridge();
                self.push_toast("Vision Hax", "Post-FX Reset", "Restored stock 0.00 ms bypass.", Duration::from_secs(3), false);
            }
            Action::ToggleDisplayFps => {
                self.cfg.display_fps = !self.cfg.display_fps;
                self.sync_bridge();
            }
            Action::ToggleDisplayTelemetry => {
                self.cfg.display_telemetry = !self.cfg.display_telemetry;
                self.sync_bridge();
            }
            Action::CyclePerfmonWindow => {
                self.perfmon_mode = ((self.perfmon_mode as i32 + step_dir).rem_euclid(3)) as u32;
                self.sync_bridge();
            }
            Action::ToggleDisplayClock => {
                self.cfg.display_clock = !self.cfg.display_clock;
                self.sync_bridge();
            }
            Action::ToggleAnalogueClock => {
                self.cfg.display_analogue_clock = !self.cfg.display_analogue_clock;
                self.sync_bridge();
            }
            Action::ToggleDisplaySpeedo => {
                self.cfg.display_speedo = !self.cfg.display_speedo;
                self.sync_bridge();
            }
            Action::ToggleSpeedoKph => {
                self.cfg.speedo_kph = !self.cfg.speedo_kph;
            }
            Action::ToggleCompass => {
                self.cfg.display_compass = !self.cfg.display_compass;
                self.sync_bridge();
            }
            Action::ToggleDisplayXyzh => {
                self.cfg.display_xyzh = !self.cfg.display_xyzh;
                self.sync_bridge();
            }
            Action::ToggleClock24h => self.cfg.clock_24h = !self.cfg.clock_24h,
            Action::ToggleCinematicBars => {
                self.cfg.cinematic_bars = !self.cfg.cinematic_bars;
                self.sync_bridge();
            }
            Action::CycleCrosshair => {
                self.cfg.crosshair_style = ((self.cfg.crosshair_style as i32 + step_dir)
                    .rem_euclid(CROSSHAIR_STYLES.len() as i32))
                    as usize;
                self.sync_bridge();
            }
            Action::ToggleShowNotifications => {
                self.cfg.show_notifications = !self.cfg.show_notifications;
                if !self.cfg.show_notifications {
                    self.toasts.clear();
                }
                self.sync_bridge();
            }
            Action::ToggleShowInstructional => self.cfg.show_instructional = !self.cfg.show_instructional,
            Action::ToggleShowDescriptionBar => self.cfg.show_description_bar = !self.cfg.show_description_bar,

            // --- Funny DirectX 12 / Metro Quirks ---
            Action::QuirkTrailer1Mode => {
                self.cfg.cinematic_bars = true;
                self.cfg.vision_preset = 4; // Metro Golden Hour
                self.cfg.vision_strength = 0.85;
                self.timescale = 0.65;
                self.execute(Action::ApplyLightingPreset(1), 0); // Vice Sunset Gold
                self.sync_bridge();
                self.push_toast(
                    "Golden Hour Mode",
                    "Metro",
                    "Cue Tom Petty — Love Is A Long Road... (0.65x + Golden Hour + 2.39:1)",
                    Duration::from_secs(6),
                    true,
                );
            }
            Action::QuirkVice1986Mode => {
                self.cfg.vision_preset = 3; // Vice 80s Neon
                self.cfg.vision_strength = 0.88;
                if let Some(theme) = THEMES.get(2) {
                    self.cfg.apply_theme(theme); // Metro City Sunset
                }
                self.execute(Action::ApplyLightingPreset(6), 0); // Vice Synthwave Magenta
                self.sync_bridge();
                self.push_toast(
                    "Metro City 1986",
                    "Flash FM",
                    "Welcome back to 1986, Tommy. Pastel suit sold separately.",
                    Duration::from_secs(6),
                    true,
                );
            }
            Action::QuirkToggleGeoFence => {
                self.geofence_alert_mode = !self.geofence_alert_mode;
                self.sync_bridge();
                if self.geofence_alert_mode {
                    sound::play(MenuSound::Error);
                    self.push_toast(
                        "Metro DOC",
                        "GEO-FENCE ALERT",
                        "Partner Mode ON — Probation officer notified of your next teleport.",
                        Duration::from_secs(5),
                        false,
                    );
                } else {
                    self.push_toast(
                        "Metro DOC",
                        "BYPASSED",
                        "Geo-fence boundary alert disabled. Enjoy Oceanfront Beach.",
                        Duration::from_secs(4),
                        false,
                    );
                }
            }
            Action::QuirkToggleDelayBadge => {
                self.cfg.uptime_badge = !self.cfg.uptime_badge;
                self.sync_bridge();
            }
            Action::QuirkPanicButton => {
                self.player_wanted_level = 0;
                self.timescale = 1.0;
                self.bullet_time_on_aim = false;
                self.emp_blackout = false;
                let _ = hook::enqueue(MainThreadCmd::SetWantedLevel(0));
                let _ = hook::enqueue(MainThreadCmd::ReplenishAndRepair);
                self.sync_bridge();
                self.push_toast(
                    "Panic Button",
                    "Clean Record",
                    "Zero stars, full health, 1.00x speed. Totally innocent Metro citizens.",
                    Duration::from_secs(5),
                    true,
                );
            }
            Action::QuirkToggleGatorVision => {
                if self.cfg.vision_preset == 2 {
                    self.cfg.vision_preset = 0;
                    self.push_toast("Gator Vision", "OFF", "Swamp thermal optics disengaged.", Duration::from_secs(3), false);
                } else {
                    self.cfg.vision_preset = 2;
                    self.cfg.vision_strength = 0.90;
                    self.push_toast("Gator Vision", "FLIR ON", "Scanning Wetlands for 12-foot swamp puppies...", Duration::from_secs(4), true);
                }
                self.sync_bridge();
            }
            Action::QuirkMetroManHeadline => {
                const HEADLINES: &[&str] = &[
                    "BREAKING NEWS: Metro resident caught spawning 8 cars inside a motel room.",
                    "METRO PD: Suspect escaped chase at 0.35x speed while holding Right-Click.",
                    "METRO DOT: Local stunt driver cleared the entire harbor bridge in zero gravity.",
                    "STORE ALERT: Offline sandbox mode active — pure local freeroam only.",
                    "BREAKING: Pure-Rust DirectX 12 overlay running smooth at 120 Hz input polling.",
                    "METEOROLOGY: Sunny in Metro City, Category 5 hurricane expected in 4 seconds.",
                    "METRO TECH: Custom Vehicle Spooner blueprint hot-reloaded in under 1 millisecond.",
                    "APEX CUSTOMS: Mechanic refuses to ask 'what's wrong with her now?'",
                    "TECH NEWS: Zero-copy DirectX 12 compositing keeps frame pacing locked.",
                    "BREAKING NEWS: Local pedestrian confused why sky suddenly turned neon magenta.",
                ];
                let msg = HEADLINES[self.metro_headline_idx % HEADLINES.len()];
                self.metro_headline_idx = self.metro_headline_idx.wrapping_add(1);
                self.push_toast("Breaking News", "METRO", msg, Duration::from_secs(6), true);
            }
            Action::QuirkF8MuscleMemory => {
                sound::play(MenuSound::Error);
                self.push_toast(
                    "Muscle Memory",
                    "F7 vs F8",
                    "10 years of pressing F8 dies hard. F7 = Menyoo here, F8 = Host shader capture!",
                    Duration::from_secs(6),
                    false,
                );
            }
            Action::TriggerShaderCapture => {
                BRIDGE.capture_requested.store(true, Ordering::Release);
                self.push_toast("Host Capture", "Frame Dump", "Queued next frame + render target capture.", Duration::from_secs(4), true);
            }
            Action::SaveOverlayScreenshot => {
                let ts = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs());
                let name = format!("shot_{ts}.png");
                let path = self.stuff_dir.join("Screenshots").join(&name);
                crate::gpu::request_composited_png(path);
                self.push_toast(
                    "Screenshot",
                    "Saved PNG",
                    &format!("Captured menyooStuff/Screenshots/{name}"),
                    Duration::from_secs(4),
                    true,
                );
            }
            Action::CycleFpsCap => {
                self.cfg.fps_cap_idx = ((self.cfg.fps_cap_idx as i32 + step_dir)
                    .rem_euclid(FPS_CAPS.len() as i32)) as usize;
                self.sync_bridge();
            }
            Action::HotReloadAll => self.hot_reload_all(),
            Action::ToggleMainHook => {
                if hook::is_installed() {
                    if self.freeze_world_photo || hook::photo_freeze_active() {
                        self.push_toast("Main-Thread Hook", "Cannot uninstall", "Turn off Freeze World and resume gameplay first.", Duration::from_secs(4), false);
                        return;
                    }
                    match hook::uninstall() {
                        Ok(()) => self.push_toast("Main-Thread Hook", "Uninstalled", "Restored original CALL rel32 bytes.", Duration::from_secs(3), false),
                        Err(reason) => self.push_toast("Main-Thread Hook", "Cannot uninstall", reason, Duration::from_secs(4), false),
                    }
                } else {
                    let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
                    match hook::install(base, &self.rvas) {
                        Ok(()) => self.push_toast("Main-Thread Hook", "LIVE Active", "Installed 5-byte CALL rel32 dispatcher!", Duration::from_secs(4), true),
                        Err(e) => {
                            sound::play(MenuSound::Error);
                            self.push_toast("Main-Thread Hook", "Status", e, Duration::from_secs(4), false);
                        }
                    }
                }
            }
            Action::UnlockBuiltinCheats => {
                if hook::has_pending_spawn() || hook::vehicle_spawn_uncertain() {
                    self.push_toast("Vehicle Spawner", "Detach refused", "Vehicle callback pending or unresolved; do not overwrite its handle.", Duration::from_secs(4), false);
                    return;
                }
                let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
                match trainer::detach_last_spawned_vehicle(base, &self.rvas) {
                    Ok(()) => self.push_toast("", "", "Detached previous spawned vehicle handle (next spawn won't despawn it).", Duration::from_secs(4), true),
                    Err(e) => self.push_toast("Menyoo", "Status", e, Duration::from_secs(3), false),
                }
            }
            Action::ScanCycleType => {
                self.scanner.scan_type = match self.scanner.scan_type {
                    ScanType::Float32 => ScanType::Int32,
                    ScanType::Int32 => ScanType::Float32,
                };
            }
            Action::ScanAdjustTarget => match self.scanner.scan_type {
                ScanType::Float32 => {
                    self.scanner.target_float = (self.scanner.target_float + step_dir as f32 * 5.0).clamp(-100_000.0, 100_000.0);
                }
                ScanType::Int32 => {
                    self.scanner.target_int = self.scanner.target_int.saturating_add(step_dir);
                }
            },
            Action::ScanFirst => {
                let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
                self.scanner.first_scan(base);
                let msg = self.scanner.last_status.clone();
                self.push_toast("Memory Scanner", "First Scan", &msg, Duration::from_secs(3), false);
            }
            Action::ScanRefine(f) => {
                self.scanner.refine(f);
                let msg = self.scanner.last_status.clone();
                self.push_toast("Memory Scanner", "Next Scan", &msg, Duration::from_secs(3), false);
            }
            Action::ScanWriteHit(idx) => {
                if self.scanner.write_hit_target(idx) {
                    self.push_toast("Memory Scanner", "LIVE Write", "Wrote target value to guest address.", Duration::from_secs(3), true);
                } else {
                    sound::play(MenuSound::Error);
                    self.push_toast("Memory Scanner", "Write Blocked", "Address no longer writable.", Duration::from_secs(3), false);
                }
            }
            Action::ScanClear => {
                self.scanner.hits.clear();
                self.scanner.last_status = "Cleared scan results.".into();
            }
            Action::ToggleDecreasePeds => {
                self.disable_all_npcs = false;
                self.sync_hook_loops();
                self.decrease_peds = !self.decrease_peds;
                self.ped_density = if self.decrease_peds { 0.15 } else { 1.0 };
                let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
                if !hook::enqueue(MainThreadCmd::SetPedDensity(self.ped_density)) && !hook::is_installed() {
                    let _ = trainer::direct_set_ped_density(base, &self.rvas, self.ped_density);
                }
                self.push_toast(
                    "Population",
                    "LIVE Ped Density",
                    &format!("Ped density set to {:.2}x", self.ped_density),
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::ToggleDecreaseVehs => {
                self.disable_all_traffic = false;
                self.sync_hook_loops();
                self.decrease_vehs = !self.decrease_vehs;
                self.veh_density = if self.decrease_vehs { 0.15 } else { 1.0 };
                let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
                if !hook::enqueue(MainThreadCmd::SetVehDensity(self.veh_density)) && !hook::is_installed() {
                    let _ = trainer::direct_set_veh_density(base, &self.rvas, self.veh_density);
                }
                self.push_toast(
                    "Population",
                    "LIVE Traffic Density",
                    &format!("Vehicle traffic density set to {:.2}x", self.veh_density),
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::AdjustPedDensity => {
                self.ped_density = ((self.ped_density + step_dir as f32 * 0.05) * 20.0).round() / 20.0;
                self.ped_density = self.ped_density.clamp(0.0, 3.0);
                self.decrease_peds = self.ped_density < 0.5;
                if self.ped_density > 0.01 && self.disable_all_npcs {
                    self.disable_all_npcs = false;
                    self.sync_hook_loops();
                }
                let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
                if !hook::enqueue(MainThreadCmd::SetPedDensity(self.ped_density)) && !hook::is_installed() {
                    let _ = trainer::direct_set_ped_density(base, &self.rvas, self.ped_density);
                }
            }
            Action::AdjustVehDensity => {
                self.veh_density = ((self.veh_density + step_dir as f32 * 0.05) * 20.0).round() / 20.0;
                self.veh_density = self.veh_density.clamp(0.0, 3.0);
                self.decrease_vehs = self.veh_density < 0.5;
                if self.veh_density > 0.01 && self.disable_all_traffic {
                    self.disable_all_traffic = false;
                    self.sync_hook_loops();
                }
                let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
                if !hook::enqueue(MainThreadCmd::SetVehDensity(self.veh_density)) && !hook::is_installed() {
                    let _ = trainer::direct_set_veh_density(base, &self.rvas, self.veh_density);
                }
            }
            Action::ToggleJumpAround => {
                self.jump_around = !self.jump_around;
                self.sync_hook_loops();
                self.push_toast(
                    "",
                    "",
                    if self.jump_around {
                        "Jump-Around Mode ON — Lowrider hydraulics engaged!"
                    } else {
                        "Jump-Around Mode OFF."
                    },
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::ToggleMeteorShower => {
                self.meteor_shower = !self.meteor_shower;
                self.sync_hook_loops();
                self.push_toast(
                    "Metro Weather Alert",
                    if self.meteor_shower { "METEOR SHOWER ON" } else { "METEOR SHOWER OFF" },
                    if self.meteor_shower {
                        "Raining fiery sky impacts around you via AddExplosion! (God Mode recommended!)"
                    } else {
                        "Skies cleared over Metro City."
                    },
                    Duration::from_secs(4),
                    self.meteor_shower,
                );
            }

            // --- Schema v8.0 Survival & Cores, Vehicle Fuel/Lights/Mods & Weapon Maintenance ---
            Action::ReplenishAllCores => {
                if hook::enqueue(MainThreadCmd::ReplenishAllCores) {
                    self.push_toast("Survival & Cores", "Pending", "Refill request queued; see runtime result.", Duration::from_secs(3), false);
                } else {
                    self.push_toast("Survival & Cores", "Hook Off", "Enable Main-Thread Hook in RVA Inspector first.", Duration::from_secs(4), false);
                }
            }
            Action::FitnessNative(action) => {
                let feature = if matches!(action, crate::native_fitness::FitnessAction::GrantCash(_)) { "Cash Transaction" } else { "Fitness / Buffs" };
                if !crate::native_fitness::enabled(&self.rvas) {
                    self.push_toast(feature, "Disabled", "Enable experimental_fitness_native only for a verified build.", Duration::from_secs(4), false);
                } else if matches!(action, crate::native_fitness::FitnessAction::GrantCash(_)) && crate::native_fitness::cash_busy() {
                    self.push_toast(feature, "Busy", "Wait for the previous transaction or cooldown.", Duration::from_secs(3), false);
                } else if hook::enqueue(MainThreadCmd::FitnessNative(action)) {
                    self.push_toast(feature, "Pending", "Queued for the separate script UpdateAll dispatcher.", Duration::from_secs(3), false);
                } else {
                    self.push_toast(feature, "Unavailable", "Hook unavailable or command queue full.", Duration::from_secs(4), false);
                }
            }
            Action::RefillSurvival(mask) => {
                if hook::survival_refill_available(&self.rvas) & mask == 0 {
                    self.push_toast("Survival & Cores", "Unavailable", "Required refill RVA missing.", Duration::from_secs(4), false);
                } else if hook::enqueue(MainThreadCmd::RefillSurvival(mask)) {
                    self.push_toast("Survival & Cores", "Pending", "Refill request queued.", Duration::from_secs(3), false);
                } else {
                    self.push_toast("Survival & Cores", "Unavailable", "Hook unavailable or command queue full.", Duration::from_secs(4), false);
                }
            }
            Action::ToggleInfArmor => {
                if !self.player_inf_armor && (!hook::is_installed() || (!crate::native_fitness::enabled(&self.rvas) && hook::survival_refill_available(&self.rvas) & hook::REFILL_ARMOR == 0)) {
                    self.push_toast("Body Armor", "Unavailable", "Native backend or armor refill RVA, and game hook required.", Duration::from_secs(4), false);
                    return;
                }
                self.player_inf_armor = !self.player_inf_armor;
                self.sync_hook_loops();
                self.push_toast("Body Armor", "Auto Refill", if self.player_inf_armor { "Armor refill loop enabled." } else { "Armor refill loop stopped." }, Duration::from_secs(3), false);
            }
            Action::CleanPedDamage => {
                if hook::enqueue(MainThreadCmd::CleanPedDamage) {
                    self.push_toast("Survival & Cores", "Clean Ped", "Cleared blood splatters, mud & wound decals!", Duration::from_secs(3), true);
                }
            }
            Action::ClearBountyAndHeat => {
                self.player_wanted_level = 0;
                if hook::enqueue(MainThreadCmd::ClearBountyAndHeat) {
                    self.push_toast("Regional Heat", "Clean Slate", "Cleared global bounty, HasBounty flag & active stars!", Duration::from_secs(4), true);
                }
            }
            Action::ToggleInfCoresSpecial => {
                if !self.player_inf_cores_special && (!hook::is_installed() || (!crate::native_fitness::enabled(&self.rvas) && hook::survival_refill_available(&self.rvas) == 0)) {
                    self.push_toast("Survival & Cores", "Unavailable", "No refill RVAs or main-thread hook.", Duration::from_secs(4), false);
                    return;
                }
                self.player_inf_cores_special = !self.player_inf_cores_special;
                self.sync_hook_loops();
                self.push_toast("Survival & Cores", "Infinite Cores & Special", if self.player_inf_cores_special { "Periodic refill of available survival components requested." } else { "Infinite cores loop OFF." }, Duration::from_secs(3), false);
            }
            Action::ToggleNoWitnesses => {
                self.player_no_witnesses = !self.player_no_witnesses;
                self.sync_hook_loops();
                let _ = hook::enqueue(MainThreadCmd::SetPedConfigFlag { flag: 380, enable: self.player_no_witnesses });
                self.push_toast("Heat Shield", if self.player_no_witnesses { "No Witnesses ON" } else { "No Witnesses OFF" }, if self.player_no_witnesses { "Nearby NPCs marked CantWitnessCrimes (PCF 113) + auto-intimidate!" } else { "NPC witness reporting restored." }, Duration::from_secs(4), false);
            }
            Action::ToggleOneShotNpcs => {
                self.player_one_shot_npcs = !self.player_one_shot_npcs;
                self.sync_hook_loops();
                self.push_toast("Combat Hax", "One-Shot Enemies", if self.player_one_shot_npcs { "Nearby NPCs tagged PCF_OneShotWillKillPed (106)!" } else { "One-Shot Enemies OFF." }, Duration::from_secs(3), false);
            }
            Action::ToggleNeverDrown => {
                self.player_never_drown = !self.player_never_drown;
                self.sync_hook_loops();
                let _ = hook::enqueue(MainThreadCmd::SetPedConfigFlag { flag: 211, enable: !self.player_never_drown });
                let _ = hook::enqueue(MainThreadCmd::SetPedConfigFlag { flag: 213, enable: !self.player_never_drown });
                self.push_toast("Survival & Cores", "Never Drown", if self.player_never_drown { "Infinite underwater breath (PCF 211 & 213 cleared)!" } else { "Normal drowning restored." }, Duration::from_secs(3), false);
            }
            Action::ToggleBulletproofInVeh => {
                self.player_bulletproof_in_veh = !self.player_bulletproof_in_veh;
                self.sync_hook_loops();
                let _ = hook::enqueue(MainThreadCmd::SetPedConfigFlag { flag: 216, enable: !self.player_bulletproof_in_veh });
                self.push_toast("Survival & Cores", "Bulletproof In Car", if self.player_bulletproof_in_veh { "PCF_CanBeShotInVehicle (216) cleared — protected inside vehicles!" } else { "Normal vehicle vulnerability restored." }, Duration::from_secs(3), false);
            }
            Action::TogglePedConfigFlag(flag) => {
                let (state_ref, invert, label) = match flag {
                    72 => (&mut self.player_leave_engine_on, false, "Keep Engine On Exit"),
                    108 => (&mut self.player_no_auto_holster, false, "Disable Auto-Holster"),
                    242 => (&mut self.player_no_melee_ko, false, "No Melee Knockout"),
                    310 => (&mut self.player_keep_props, true, "Never Lose Hat / Props"),
                    123 => (&mut self.player_stealth_stance, false, "Force Stealth Stance"),
                    477 => (&mut self.player_zero_g_ragdoll, false, "Zero-G Ragdoll"),
                    _ => return,
                };
                *state_ref = !*state_ref;
                let on = *state_ref;
                let flag_val = if invert { !on } else { on };
                let _ = hook::enqueue(MainThreadCmd::SetPedConfigFlag { flag, enable: flag_val });
                let msg = if on {
                    format!("Enabled (PCF {flag} = {flag_val})")
                } else {
                    format!("Disabled (PCF {flag} = {flag_val})")
                };
                self.push_toast("Sandbox Engine Ped Flags", label, &msg, Duration::from_secs(3), false);
            }
            Action::RefillVehicleFuel => {
                if hook::enqueue(MainThreadCmd::RefillVehicleFuel) {
                    self.push_toast("Sandbox Engine Fuel", "Refill requested", "Waiting for fuel tank readback.", Duration::from_secs(3), false);
                }
            }
            Action::ToggleVehInfFuel => {
                if !self.veh_inf_fuel && (!hook::is_installed() || self.rvas.fn_get_veh_fuel_comp == 0 || (self.rvas.fn_veh_set_all_fuel_tanks == 0 && self.rvas.fn_veh_refill_fuel_tank == 0)) {
                    self.push_toast("Vehicle Fuel", "Unavailable", "Main-thread hook and fuel getter/refill RVAs required.", Duration::from_secs(4), false);
                    return;
                }
                self.veh_inf_fuel = !self.veh_inf_fuel;
                self.sync_hook_loops();
                if self.veh_inf_fuel {
                    let _ = hook::enqueue(MainThreadCmd::RefillVehicleFuel);
                }
                self.push_toast("Sandbox Engine Fuel", "Infinite Fuel", if self.veh_inf_fuel { "Periodic fuel refill requested." } else { "Periodic refill stopped; Fuel Burn Rate is unchanged." }, Duration::from_secs(3), false);
            }
            Action::SuperWashVehicle => {
                self.veh_dirt_level = 0.0;
                if hook::enqueue(MainThreadCmd::SuperWashVehicle) {
                    self.push_toast("Apex Customs", "4-Layer Super Wash", "Wiped dirt, mud, blood & snow layers cleanly!", Duration::from_secs(3), true);
                }
            }
            Action::ToggleVehHeadlights => {
                self.veh_headlights = !self.veh_headlights;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleHeadlights(self.veh_headlights));
            }
            Action::ToggleVehHighBeams => {
                self.veh_high_beams = !self.veh_high_beams;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleHighBeams(self.veh_high_beams));
            }
            Action::ToggleVehAuxLights => {
                self.veh_aux_lights = !self.veh_aux_lights;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleAuxLights(self.veh_aux_lights));
            }
            Action::ToggleVehSiren => {
                self.veh_siren = !self.veh_siren;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleSiren(self.veh_siren));
                self.push_toast("Vehicle Lights", "Siren / Beacon", if self.veh_siren { "Emergency siren & beacon ON!" } else { "Emergency siren OFF." }, Duration::from_secs(3), false);
            }
            Action::AdjustVehLightMult => {
                self.veh_light_mult = ((self.veh_light_mult + step_dir as f32 * 0.5) * 2.0).round() / 2.0;
                self.veh_light_mult = self.veh_light_mult.clamp(0.5, 10.0);
                let _ = hook::enqueue(MainThreadCmd::SetVehicleLightMult(self.veh_light_mult));
            }
            Action::AdjustVehLightMode => {
                self.veh_light_mode = ((self.veh_light_mode as i32 + step_dir).rem_euclid(5)) as u32;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleLightMode(self.veh_light_mode));
            }
            Action::ToggleVehModBit(bit) => {
                let mask = 1u64 << bit;
                let next_on = (self.veh_mod_bits_mask & mask) == 0;
                if next_on {
                    self.veh_mod_bits_mask |= mask;
                } else {
                    self.veh_mod_bits_mask &= !mask;
                }
                let _ = hook::enqueue(MainThreadCmd::SetVehicleModBit { bit, enable: next_on });
                self.push_toast("Apex Customs", if next_on { "Mod Installed" } else { "Mod Removed" }, &format!("eVehicleModType bit #{bit} = {next_on}"), Duration::from_secs(3), next_on);
            }
            Action::AdjustVehSmokeR => {
                self.veh_smoke_rgb[0] = (self.veh_smoke_rgb[0] as i32 + step_dir * 5).clamp(0, 255) as u8;
                self.veh_mod_bits_mask |= 1u64 << 26;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleTireSmokeRgb(self.veh_smoke_rgb));
            }
            Action::AdjustVehSmokeG => {
                self.veh_smoke_rgb[1] = (self.veh_smoke_rgb[1] as i32 + step_dir * 5).clamp(0, 255) as u8;
                self.veh_mod_bits_mask |= 1u64 << 26;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleTireSmokeRgb(self.veh_smoke_rgb));
            }
            Action::AdjustVehSmokeB => {
                self.veh_smoke_rgb[2] = (self.veh_smoke_rgb[2] as i32 + step_dir * 5).clamp(0, 255) as u8;
                self.veh_mod_bits_mask |= 1u64 << 26;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleTireSmokeRgb(self.veh_smoke_rgb));
            }
            Action::ToggleVehCarJump => {
                self.veh_car_jump = !self.veh_car_jump;
                self.sync_hook_loops();
                self.push_toast("Driving Hax", "Car Jump", if self.veh_car_jump { "Press Spacebar or RB while driving to bunny-hop!" } else { "Car Jump OFF." }, Duration::from_secs(3), false);
            }
            Action::ToggleVehSuperBrake => {
                self.veh_super_brake = !self.veh_super_brake;
                self.sync_hook_loops();
                self.push_toast("Driving Hax", "Super Brake", if self.veh_super_brake { "Hold X while driving for instant stop!" } else { "Super Brake OFF." }, Duration::from_secs(3), false);
            }
            Action::ToggleVehStickyTires => {
                self.veh_sticky_tires = !self.veh_sticky_tires;
                self.sync_hook_loops();
                self.push_toast("Driving Hax", "Sticky Tires", if self.veh_sticky_tires { "Extra road grip & downforce ON!" } else { "Sticky Tires OFF." }, Duration::from_secs(3), false);
            }
            Action::VehicleHopNow => {
                let _ = hook::enqueue(MainThreadCmd::VehicleHopNow);
            }
            Action::VehicleInstantStop => {
                let _ = hook::enqueue(MainThreadCmd::VehicleInstantStop);
            }
            Action::ToggleNoWepDegradation => {
                let next = !self.wep_no_degradation;
                if !hook::enqueue(MainThreadCmd::SetWeaponNeverDegrade(next)) {
                    self.push_toast("Armory", "Unavailable", "Main-thread hook unavailable or command queue full.", Duration::from_secs(4), false);
                    return;
                }
                self.wep_no_degradation = next;
                self.sync_hook_loops();
                self.push_toast("Armory", "No Weapon Wear", if self.wep_no_degradation { "Wear protection requested; see Armory State." } else { "Release requested; original tracked flag bits will be restored." }, Duration::from_secs(4), false);
            }
            Action::CleanActiveWeapon => {
                if hook::enqueue(MainThreadCmd::CleanActiveWeapon) {
                    self.push_toast("Armory", "Weapon Cleaned", "Zeroed active weapon rust, mud & soot to 0%!", Duration::from_secs(3), true);
                }
            }
            Action::ToggleFastReloadFlag => {
                self.wep_fast_reload = !self.wep_fast_reload;
                let _ = hook::enqueue(MainThreadCmd::SetPedConfigFlag { flag: 424, enable: self.wep_fast_reload });
                self.push_toast("Armory", "Fast Reloads", if self.wep_fast_reload { "PCF_DisableReloadMultiplier (424) ON!" } else { "Normal reload penalties restored." }, Duration::from_secs(3), false);
            }
            Action::CycleWeaponAmmoType => {
                if hook::enqueue(MainThreadCmd::CycleWeaponAmmoType) {
                    self.push_toast("Armory", "Ammo Variant", "Cycled active weapon ammo type (Standard / Express / HP / AP)!", Duration::from_secs(3), true);
                }
            }

            // --- Schema v9.0 Full Menyoo Remake Handlers ---
            Action::CyclePedSpawnRole => {
                self.ped_spawn_role = ((self.ped_spawn_role as i32 + step_dir).rem_euclid(PED_SPAWN_ROLES.len() as i32)) as u8;
            }
            Action::CyclePedWeapon => {
                let count = {
                    let mut n = self.live_weapons.iter().filter(|w| w.is_firearm && w.cat_direct_ok).count();
                    if n == 0 {
                        n = self.live_weapons.iter().filter(|w| w.is_firearm).count();
                    }
                    if n == 0 {
                        n = self.live_weapons.len();
                    }
                    n.max(1)
                };
                self.ped_weapon_idx = ((self.ped_weapon_idx as i32 + step_dir).rem_euclid(count as i32)) as usize;
                self.sync_default_ped_gear();
            }
            Action::TogglePedSpawnInvincible => {
                self.ped_spawn_invincible = !self.ped_spawn_invincible;
            }
            Action::SpawnArmedDefender => {
                if self.live_peds.is_empty() {
                    self.rescan_live_peds(false);
                }
                let hash64 = self.pick_humanoid_ped_hash(0);
                let (wep_hash, wep_name) = self.selected_ped_weapon();
                if hook::enqueue(MainThreadCmd::SpawnPedEx {
                    hash64,
                    role: 1,
                    weapon_hash32: wep_hash,
                    invincible: self.ped_spawn_invincible,
                    add_to_spooner: true,
                }) {
                    self.sync_hook_loops();
                    self.push_toast("Squad AI", "Queued", &format!("Bodyguard request ({wep_name})."), Duration::from_secs(3), false);
                } else {
                    self.push_toast("Squad AI", "Hook Off", "Enable Main-Thread Hook in RVA Inspector first.", Duration::from_secs(4), false);
                }
            }
            Action::SpawnArmedAttacker => {
                if self.live_peds.is_empty() {
                    self.rescan_live_peds(false);
                }
                let hash64 = self.pick_humanoid_ped_hash(1);
                let (wep_hash, wep_name) = self.selected_ped_weapon();
                if hook::enqueue(MainThreadCmd::SpawnPedEx {
                    hash64,
                    role: 2,
                    weapon_hash32: wep_hash,
                    invincible: false,
                    add_to_spooner: true,
                }) {
                    self.sync_hook_loops();
                    self.push_toast("Squad AI", "Queued", &format!("Attacker request ({wep_name})."), Duration::from_secs(3), false);
                } else {
                    self.push_toast("Squad AI", "Hook Off", "Enable Main-Thread Hook in RVA Inspector first.", Duration::from_secs(4), false);
                }
            }
            Action::SpawnGangWar3v3 => {
                if self.live_peds.is_empty() {
                    self.rescan_live_peds(false);
                }
                let hash64 = self.pick_humanoid_ped_hash(0);
                let (wep_hash, wep_name) = self.selected_ped_weapon();
                if hook::enqueue(MainThreadCmd::SpawnGangWarSquad {
                    hash64,
                    weapon_hash32: wep_hash,
                    defenders: 3,
                    attackers: 3,
                }) {
                    self.sync_hook_loops();
                    self.push_toast("3v3 Squad Shootout", "Queued", &format!("3v3 squad request ({wep_name}); waiting for streaming."), Duration::from_secs(4), false);
                } else {
                    self.push_toast("Squad AI", "Hook Off", "Enable Main-Thread Hook in RVA Inspector first.", Duration::from_secs(4), false);
                }
            }
            Action::ClonePlayerPed(role) => {
                let (wep_hash, wep_name) = self.selected_ped_weapon();
                if hook::enqueue(MainThreadCmd::ClonePlayerPed {
                    role,
                    weapon_hash32: wep_hash,
                    invincible: role == 1 && self.ped_spawn_invincible,
                }) {
                    self.sync_hook_loops();
                    let lbl = if role == 1 { "Friendly Defender Twin" } else { "Evil Attacker Twin" };
                    self.push_toast("Clone Player", lbl, &format!("Spawning player clone armed with {wep_name}!"), Duration::from_secs(3), true);
                } else {
                    self.push_toast("Clone Player", "Hook Off", "Enable Main-Thread Hook in RVA Inspector first.", Duration::from_secs(4), false);
                }
            }
            Action::CommandDefenders(mode) => {
                if hook::enqueue(MainThreadCmd::CommandDefenders { mode }) {
                    let msg = match mode {
                        0 => "Defenders engaging nearest hostile threat!",
                        1 => "Defenders regrouping & following player!",
                        2 => "Defenders holding & guarding current position!",
                        _ => "Defenders putting hands up!",
                    };
                    self.push_toast("Squad Order", "LIVE AI", msg, Duration::from_secs(3), true);
                }
            }
            Action::ArmAllBodyguards => {
                let (wep_hash, wep_name) = self.selected_ped_weapon();
                if hook::enqueue(MainThreadCmd::ArmAllBodyguards { weapon_hash32: wep_hash }) {
                    self.push_toast("Squad AI", "Re-Armed", &format!("Equipped all Defenders with {wep_name}!"), Duration::from_secs(3), true);
                }
            }
            Action::ClearAttackers => {
                let _ = hook::enqueue(MainThreadCmd::ClearAttackers);
                self.sync_hook_loops();
                self.push_toast("Squad AI", "Cleared", "Dismissed all spawned hostile Attackers.", Duration::from_secs(3), false);
            }
            Action::TogglePedRiot => {
                self.ped_riot_mode = !self.ped_riot_mode;
                self.sync_hook_loops();
                self.push_toast(
                    "World Chaos",
                    if self.ped_riot_mode { "PED RIOT ON!" } else { "Ped Riot OFF" },
                    if self.ped_riot_mode { "Sandbox NPCs are now brawling each other in the streets!" } else { "NPC riot loop disabled." },
                    Duration::from_secs(4),
                    self.ped_riot_mode,
                );
            }
            Action::ForcePlayerRagdoll => {
                if hook::enqueue(MainThreadCmd::ForcePlayerRagdoll) {
                    self.push_toast("Player Physics", "Ragdoll!", "Triggered ragdoll impulse on player ped!", Duration::from_secs(2), false);
                }
            }
            Action::ClearPlayerTasks => {
                if hook::enqueue(MainThreadCmd::ClearPlayerTasks) {
                    self.push_toast("Player Options", "Tasks Cleared", "Cleared all active tasks on local player ped!", Duration::from_secs(3), false);
                }
            }
            Action::ToggleVehInvisible => {
                if !self.veh_invisible && (!hook::is_installed() || self.rvas.fn_set_entity_alpha == 0 || self.rvas.fn_reset_entity_alpha == 0) {
                    self.push_toast("Invisible Vehicle", "Unavailable", "Main-thread hook and alpha set/reset RVAs required.", Duration::from_secs(4), false);
                    return;
                }
                self.veh_invisible = !self.veh_invisible;
                self.sync_hook_loops();
                self.push_toast("Vehicle Options", "Invisible Vehicle", if self.veh_invisible { "Hide requested." } else { "Release requested for recorded vehicle." }, Duration::from_secs(3), false);
            }
            Action::ToggleVehFrozen => {
                if !self.veh_frozen && (self.freeze_world_photo || hook::photo_freeze_active()) {
                    self.push_toast("Vehicle Freeze", "Unavailable", "Release Freeze World and resume gameplay first.", Duration::from_secs(4), false);
                    return;
                }
                if !self.veh_frozen && (!hook::is_installed() || self.rvas.fn_phys_freeze == 0 || self.rvas.fn_phys_unfreeze == 0) {
                    self.push_toast("Vehicle Freeze", "Unavailable", "Main-thread hook and freeze/unfreeze RVAs required.", Duration::from_secs(4), false);
                    return;
                }
                self.veh_frozen = !self.veh_frozen;
                self.sync_hook_loops();
                self.push_toast("Vehicle Options", "Vehicle Freeze", if self.veh_frozen { "Freeze requested." } else { "Release requested; No-Clip may still own the vehicle." }, Duration::from_secs(3), false);
            }
            Action::ToggleVehRainbowNeon => {
                self.veh_rainbow_neon = !self.veh_rainbow_neon;
                if self.veh_rainbow_neon {
                    self.veh_neon_enabled = true;
                    let _ = hook::enqueue(MainThreadCmd::SetVehicleNeonEnabled(true));
                }
                self.sync_hook_loops();
                self.push_toast("Apex Customs", "Rainbow Neon", if self.veh_rainbow_neon { "30 Hz HSV Rainbow Underglow Neon ON!" } else { "Rainbow Neon OFF." }, Duration::from_secs(3), false);
            }
            Action::ToggleVehAutoFlip => {
                self.veh_auto_flip = !self.veh_auto_flip;
                self.sync_hook_loops();
                self.push_toast("Vehicle Options", "Auto-Flip Loop", if self.veh_auto_flip { "Auto-Flip Upright ON!" } else { "Auto-Flip OFF." }, Duration::from_secs(3), false);
            }
            Action::ToggleVehBulletproofTires => {
                self.veh_bulletproof_tires = !self.veh_bulletproof_tires;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleBulletproofTires(self.veh_bulletproof_tires));
                self.push_toast("Apex Customs", "Bulletproof Tires", if self.veh_bulletproof_tires { "Native SET_VEHICLE_TYRES_CAN_BURST(false) ON!" } else { "Normal burst-able tires restored." }, Duration::from_secs(3), self.veh_bulletproof_tires);
            }
            Action::ToggleVehDriftMode => {
                let next = !self.veh_drift_mode;
                if next && (self.veh_grip_mult - 1.0).abs() >= 0.01 {
                    self.push_toast("Drift Tires", "Unavailable", "Reset Grip Multiplier to 1x first.", Duration::from_secs(4), false);
                    return;
                }
                if next && (self.rvas.fn_veh_set_reduce_grip == 0 || self.rvas.fn_get_script_handle_for_entity == 0) {
                    self.push_toast("Drift Tires", "Unavailable", "Native reduce-grip and handle getter RVAs required.", Duration::from_secs(4), false);
                    return;
                }
                if !hook::enqueue(MainThreadCmd::SetVehicleDriftMode(next)) {
                    self.push_toast("Drift Tires", "Unavailable", "Main-thread hook unavailable or command queue full.", Duration::from_secs(4), false);
                    return;
                }
                self.veh_drift_mode = next;
                self.push_toast("Apex Customs", "Drift Tires", if next { "Drift requested; see Grip State." } else { "Release requested for recorded vehicle." }, Duration::from_secs(3), false);
            }
            Action::AdjustVehGripMult => {
                let raw = self.veh_grip_mult + step_dir as f32 * 0.15;
                // Always allow returning to neutral when crossing 1x, including from the 1.35x upgrade.
                let next = if (self.veh_grip_mult < 1.0 && raw >= 1.0) || (self.veh_grip_mult > 1.0 && raw <= 1.0) {
                    1.0
                } else { ((raw * 20.0).round() / 20.0).clamp(0.25, 2.50) };
                if next != 1.0 && (self.veh_drift_mode || self.rvas.fn_get_veh_wheel_comp == 0 || self.rvas.fn_get_veh_engine_comp == 0) {
                    self.push_toast("Vehicle Grip", "Unavailable", "Disable Drift; wheel and engine component getters required.", Duration::from_secs(4), false);
                    return;
                }
                if hook::enqueue(MainThreadCmd::SetVehicleGripMult(next)) {
                    self.veh_grip_mult = next;
                } else {
                    self.push_toast("Vehicle Grip", "Unavailable", "Main-thread hook unavailable or command queue full.", Duration::from_secs(4), false);
                }
            }
            Action::VehicleStunt(kind) => {
                if hook::enqueue(MainThreadCmd::VehicleStunt { kind }) {
                    let lbl = match kind {
                        0 => "Nitro Forward Boost (+36 m/s)!",
                        1 => "Reverse Slam (-26 m/s)!",
                        2 => "Sky Launch (+22 m/s)!",
                        _ => "Side Barrel Kick!",
                    };
                    self.push_toast("Vehicle Stunts", "LAUNCH!", lbl, Duration::from_secs(2), true);
                }
            }
            Action::ForcePushShockwave => {
                if hook::enqueue(MainThreadCmd::ForcePushShockwave { radius: 40.0, strength: 30.0 }) {
                    self.push_toast("World Chaos", "FORCE PUSH!", "Blasted nearby cars & NPCs radially outward!", Duration::from_secs(3), true);
                }
            }
            Action::ToggleBlackHole => {
                self.black_hole_mode = !self.black_hole_mode;
                self.sync_hook_loops();
                self.push_toast("World Chaos", if self.black_hole_mode { "BLACK HOLE ON!" } else { "Black Hole OFF" }, if self.black_hole_mode { "Pulling nearby cars & NPCs into a swirling vortex 18m ahead!" } else { "Vortex collapsed." }, Duration::from_secs(4), self.black_hole_mode);
            }
            Action::FreezeNearbyVehicles(freeze) => {
                if hook::enqueue(MainThreadCmd::FreezeNearbyVehicles { radius: 60.0, freeze }) {
                    self.push_toast("World Chaos", if freeze { "Traffic Frozen" } else { "Traffic Unfrozen" }, if freeze { "Froze nearby NPC traffic within 60m." } else { "Unfroze nearby NPC traffic." }, Duration::from_secs(3), false);
                }
            }
            Action::FreezeNearbyPeds(freeze) => {
                if hook::enqueue(MainThreadCmd::FreezeNearbyPeds { radius: 60.0, freeze }) {
                    self.push_toast("World Chaos", if freeze { "Peds Frozen" } else { "Peds Unfrozen" }, if freeze { "Froze nearby NPCs within 60m." } else { "Unfroze nearby NPCs." }, Duration::from_secs(3), false);
                }
            }
            Action::LaunchNearbyVehicles => {
                if hook::enqueue(MainThreadCmd::LaunchNearbyVehicles { radius: 55.0, upward: 18.0 }) {
                    self.push_toast("World Chaos", "CAR-MAGEDDON!", "Launched nearby NPC vehicles +18 m/s skyward!", Duration::from_secs(3), true);
                }
            }
            Action::MakeNearbyPedsSurrender => {
                if hook::enqueue(MainThreadCmd::MakeNearbyPedsSurrender { radius: 45.0 }) {
                    self.push_toast("World Chaos", "Hands Up!", "Ordered nearby NPCs to surrender via TASK_HANDS_UP!", Duration::from_secs(3), true);
                }
            }
            Action::SpoonerSelectIndex(idx) => {
                let _ = hook::enqueue(MainThreadCmd::SpoonerSelectIndex(idx));
            }
            Action::SpoonerTeleportToSelected => {
                if hook::enqueue(MainThreadCmd::SpoonerTeleportToSelected) {
                    self.push_toast("Spooner DB", "Teleported", "Warped beside selected Spooner entity!", Duration::from_secs(3), true);
                }
            }
            Action::SpoonerBringSelected => {
                if hook::enqueue(MainThreadCmd::SpoonerBringSelected) {
                    self.push_toast("Spooner DB", "Brought Entity", "Warped selected Spooner entity 3.5m ahead!", Duration::from_secs(3), true);
                }
            }
            Action::SpoonerTaskSelectedPed(role) => {
                let (wep_hash, _) = self.selected_ped_weapon();
                if hook::enqueue(MainThreadCmd::SpoonerTaskSelectedPed {
                    role,
                    weapon_hash32: wep_hash,
                }) {
                    let msg = match role {
                        1 => "Selected Ped -> Armed Defending Bodyguard!",
                        2 => "Selected Ped -> Armed Hostile Attacker!",
                        3 => "Selected Ped -> TASK_HANDS_UP!",
                        5 => "Selected Ped -> TASK_USE_NEAREST_SCENARIO!",
                        6 => "Selected Ped -> Driving Car (Wander)!",
                        7 => "Selected Ped -> Chasing You In Vehicle!",
                        _ => "Selected Ped -> CLEAR_PED_TASKS!",
                    };
                    self.push_toast("Spooner Ped AI", "Tasked", msg, Duration::from_secs(3), true);
                }
            }
            Action::SpoonerAdjustAttachX => {
                let _ = hook::enqueue(MainThreadCmd::SpoonerAdjustAttachOffset { dx: step_dir as f32 * 0.2, dy: 0.0, dz: 0.0 });
            }
            Action::SpoonerAdjustAttachY => {
                let _ = hook::enqueue(MainThreadCmd::SpoonerAdjustAttachOffset { dx: 0.0, dy: step_dir as f32 * 0.2, dz: 0.0 });
            }
            Action::SpoonerAdjustAttachZ => {
                let _ = hook::enqueue(MainThreadCmd::SpoonerAdjustAttachOffset { dx: 0.0, dy: 0.0, dz: step_dir as f32 * 0.2 });
            }

            // --- Schema v10.0 Complete MenyooSP + Sandbox Engine Parity Handlers ---
            Action::UseNearestScenario => {
                if hook::enqueue(MainThreadCmd::UseNearestScenario) {
                    self.push_toast("World Scenarios", "LIVE AI", "Issued TASK_USE_NEAREST_SCENARIO_TO_POS!", Duration::from_secs(3), true);
                }
            }
            Action::ToggleDrunkMode => {
                self.player_drunk_mode = !self.player_drunk_mode;
                self.sync_hook_loops();
                self.push_toast("Player Physics", if self.player_drunk_mode { "Drunk Mode ON" } else { "Drunk Mode OFF" }, if self.player_drunk_mode { "Staggered walking sway enabled!" } else { "Sobered up cleanly." }, Duration::from_secs(3), false);
            }
            Action::ToggleSuperSwim => {
                self.player_super_swim = !self.player_super_swim;
                self.sync_hook_loops();
                self.push_toast("Player Physics", if self.player_super_swim { "Super Swim ON" } else { "Super Swim OFF" }, if self.player_super_swim { "Hold Shift + W in water for turbo swim + infinite breath!" } else { "Normal swim speed restored." }, Duration::from_secs(3), false);
            }
            Action::SpawnEscortConvoy => {
                if self.live_peds.is_empty() {
                    self.rescan_live_peds(false);
                }
                let ped_h = self.pick_humanoid_ped_hash(0);
                let veh_h = self
                    .live_vehicles
                    .iter()
                    .find(|v| v.category == "Cars")
                    .or_else(|| self.rvas.builtin_vehicles.first())
                    .map_or(0, |v| v.hash64);
                let (wep_h, wep_name) = self.selected_ped_weapon();
                if hook::enqueue(MainThreadCmd::SpawnEscortConvoy {
                    veh_hash64: veh_h,
                    ped_hash64: ped_h,
                    weapon_hash32: wep_h,
                }) {
                    self.sync_hook_loops();
                    self.push_toast("Squad Convoy", "Queued", &format!("Escort vehicle + 2 crew ({wep_name}); waiting for callback."), Duration::from_secs(4), false);
                } else {
                    self.push_toast("Squad Convoy", "Hook Off", "Enable Main-Thread Hook in RVA Inspector first.", Duration::from_secs(4), false);
                }
            }
            Action::AutoPilotDriveToWaypoint => {
                if hook::enqueue(MainThreadCmd::AutoPilotDriveToWaypoint) {
                    self.push_toast("Auto-Pilot AI", "Pending", "Drive-to-waypoint request queued.", Duration::from_secs(4), false);
                } else {
                    self.push_toast("Auto-Pilot AI", "Unavailable", "Main-thread hook unavailable or command queue full.", Duration::from_secs(4), false);
                }
            }
            Action::AutoPilotDriveWander => {
                if hook::enqueue(MainThreadCmd::AutoPilotDriveWander) {
                    self.push_toast("Auto-Pilot AI", "Cruising Metro", "Native TASK_VEHICLE_DRIVE_WANDER engaged!", Duration::from_secs(4), true);
                }
            }
            Action::AutoPilotStop => {
                if hook::enqueue(MainThreadCmd::AutoPilotStop) {
                    self.push_toast("Auto-Pilot AI", "Stopped", "Cancelled active Auto-Pilot driving task.", Duration::from_secs(3), false);
                }
            }
            Action::AdjustAutoPilotSpeed => {
                self.autopilot_speed = (self.autopilot_speed + step_dir as f32 * 4.0).clamp(12.0, 85.0);
                self.sync_hook_loops();
            }
            Action::CycleAutoPilotStyle => {
                self.autopilot_style = ((self.autopilot_style as i32 + step_dir).rem_euclid(AUTOPILOT_STYLES.len() as i32)) as u32;
                self.sync_hook_loops();
            }
            Action::ToggleVehDriveOnWater => {
                self.veh_drive_on_water = !self.veh_drive_on_water;
                self.sync_hook_loops();
                self.push_toast("Vehicle Hax", if self.veh_drive_on_water { "Drive On Water ON" } else { "Drive On Water OFF" }, if self.veh_drive_on_water { "Glide across Metro ocean & canals at chosen plane height!" } else { "Normal water buoyancy restored." }, Duration::from_secs(3), self.veh_drive_on_water);
            }
            Action::AdjustWaterPlaneZ => {
                self.water_plane_z = ((self.water_plane_z + step_dir as f32 * 0.5) * 10.0).round() / 10.0;
                self.water_plane_z = self.water_plane_z.clamp(-5.0, 25.0);
                self.sync_hook_loops();
            }
            Action::ToggleVehSuperDownforce => {
                self.veh_super_downforce = !self.veh_super_downforce;
                self.sync_hook_loops();
                self.push_toast("Vehicle Hax", if self.veh_super_downforce { "Wall Grip ON" } else { "Wall Grip OFF" }, if self.veh_super_downforce { "Super downforce along -up axis active while driving!" } else { "Normal downforce restored." }, Duration::from_secs(3), false);
            }
            Action::ToggleVehRampPlow => {
                self.veh_ramp_plow = !self.veh_ramp_plow;
                self.sync_hook_loops();
                self.push_toast("Vehicle Hax", if self.veh_ramp_plow { "PHANTOM WEDGE ON!" } else { "Ramp Plow OFF" }, if self.veh_ramp_plow { "Oncoming traffic will be launched skyward out of your lane!" } else { "Normal collisions restored." }, Duration::from_secs(3), self.veh_ramp_plow);
            }
            Action::AdjustVehGloss => {
                self.veh_gloss = ((self.veh_gloss + step_dir as f32 * 0.1) * 10.0).round() / 10.0;
                self.veh_gloss = self.veh_gloss.clamp(0.0, 1.0);
                let _ = hook::enqueue(MainThreadCmd::SetVehicleGloss(self.veh_gloss));
            }
            Action::AdjustVehLivery => {
                self.veh_livery = ((self.veh_livery as i32 + step_dir).rem_euclid(32)) as u8;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleLivery(self.veh_livery));
            }
            Action::AdjustVehFuelRate => {
                let next = (((self.veh_fuel_rate + step_dir as f32 * 0.25) * 4.0).round() / 4.0).clamp(0.0, 5.0);
                if next != 1.0 && (self.rvas.fn_get_veh_fuel_comp == 0 || self.rvas.fn_veh_set_fuel_rate == 0 || self.rvas.fn_get_script_handle_for_entity == 0) {
                    self.push_toast("Fuel Burn Rate", "Unavailable", "Fuel getter, setter and script handle RVAs required.", Duration::from_secs(4), false);
                    return;
                }
                if hook::enqueue(MainThreadCmd::SetVehicleFuelRate(next)) {
                    self.veh_fuel_rate = next;
                } else {
                    self.push_toast("Fuel Burn Rate", "Unavailable", "Main-thread hook unavailable or command queue full.", Duration::from_secs(4), false);
                }
            }
            Action::ToggleAimbot => {
                self.wep_aimbot = !self.wep_aimbot;
                self.sync_hook_loops();
                self.push_toast("Armory", if self.wep_aimbot { "Soft-Lock Aimbot ON" } else { "Aimbot OFF" }, if self.wep_aimbot { "Hold RMB + LMB to lock lethal strikes onto aimed hostile peds!" } else { "Manual aim restored." }, Duration::from_secs(3), self.wep_aimbot);
            }
            Action::ToggleWeaponFlashlight => {
                self.wep_flashlight = !self.wep_flashlight;
                let _ = hook::enqueue(MainThreadCmd::SetWeaponFlashlight(self.wep_flashlight));
                self.push_toast("Armory", "Tactical Light", if self.wep_flashlight { "Enabled weapon flashlight/laser component!" } else { "Disabled weapon flashlight component." }, Duration::from_secs(3), false);
            }
            Action::ToggleAntiGravTraffic => {
                self.anti_grav_traffic = !self.anti_grav_traffic;
                self.sync_hook_loops();
                self.push_toast("World Chaos", if self.anti_grav_traffic { "ANTI-GRAV TRAFFIC ON!" } else { "Anti-Grav Traffic OFF" }, if self.anti_grav_traffic { "Nearby Metro traffic is floating into zero-G!" } else { "Normal traffic gravity restored." }, Duration::from_secs(3), self.anti_grav_traffic);
            }
            Action::ToggleRainbowTraffic => {
                self.rainbow_traffic = !self.rainbow_traffic;
                self.sync_hook_loops();
                self.push_toast("World Chaos", if self.rainbow_traffic { "RAINBOW TRAFFIC ON!" } else { "Rainbow Traffic OFF" }, if self.rainbow_traffic { "Nearby NPC vehicles are cycling neon RGB paint!" } else { "Rainbow traffic stopped." }, Duration::from_secs(3), self.rainbow_traffic);
            }
            Action::SpoonerCycleAttachTarget => {
                let cur = hook::spooner_attach_target() as i32;
                let next = (cur + step_dir).rem_euclid(SPOONER_ATTACH_TARGETS.len() as i32) as u32;
                let _ = hook::enqueue(MainThreadCmd::SpoonerSetAttachTarget(next));
                let lbl = SPOONER_ATTACH_TARGETS[next as usize];
                self.push_toast("Menya-Car Builder", "Attach Target", &format!("Target set to: {lbl}"), Duration::from_secs(3), next != 0);
            }
            Action::SpoonerAdjustAttachPitch => {
                let _ = hook::enqueue(MainThreadCmd::SpoonerAdjustAttachRot { dpitch_deg: step_dir as f32 * 15.0, droll_deg: 0.0, dyaw_deg: 0.0 });
            }
            Action::SpoonerAdjustAttachRoll => {
                let _ = hook::enqueue(MainThreadCmd::SpoonerAdjustAttachRot { dpitch_deg: 0.0, droll_deg: step_dir as f32 * 15.0, dyaw_deg: 0.0 });
            }
            Action::SpoonerAdjustAttachYaw => {
                let _ = hook::enqueue(MainThreadCmd::SpoonerAdjustAttachRot { dpitch_deg: 0.0, droll_deg: 0.0, dyaw_deg: step_dir as f32 * 15.0 });
            }
            Action::SpoonerResetAttachTransform => {
                let _ = hook::enqueue(MainThreadCmd::SpoonerResetAttachTransform);
                self.push_toast("Object Spooner", "Attach Reset", "Reset 6-DOF attachment XYZ & Pitch/Roll/Yaw!", Duration::from_secs(2), false);
            }

            // --- Schema v11.0 Complete Master Edition Handlers ---
            Action::WipeAllCrimeHeat => {
                self.player_wanted_level = 0;
                if hook::enqueue(MainThreadCmd::WipeAllCrimeHeat) {
                    self.push_toast("Metro Stealth", "Crime Heat Wiped", "Cleared wanted stars, vehicle plate heat, hot zones & bounty!", Duration::from_secs(4), true);
                }
            }
            Action::ToggleCctvStealthShield => {
                self.player_cctv_shield = !self.player_cctv_shield;
                let _ = hook::enqueue(MainThreadCmd::SetCctvStealthShield(self.player_cctv_shield));
                self.push_toast("Metro Stealth", if self.player_cctv_shield { "CCTV Shield ON" } else { "CCTV Shield OFF" }, if self.player_cctv_shield { "Security cameras & witnesses cannot identify you!" } else { "Normal surveillance awareness restored." }, Duration::from_secs(3), self.player_cctv_shield);
            }
            Action::ToggleNoOpenCarryPanic => {
                self.player_no_open_carry_panic = !self.player_no_open_carry_panic;
                self.sync_hook_loops();
                self.push_toast("Metro Stealth", if self.player_no_open_carry_panic { "Open-Carry Calm ON" } else { "Open-Carry Calm OFF" }, if self.player_no_open_carry_panic { "NPCs will not panic when you carry weapons openly!" } else { "Normal open-carry NPC reactions restored." }, Duration::from_secs(3), false);
            }
            Action::ToggleBreatheFire => {
                self.player_breathe_fire = !self.player_breathe_fire;
                self.sync_hook_loops();
                self.push_toast("Superpowers", if self.player_breathe_fire { "Breathe Fire ON" } else { "Breathe Fire OFF" }, if self.player_breathe_fire { "Close menu & hold F on foot to breathe flame streams!" } else { "Dragon breath disabled." }, Duration::from_secs(4), self.player_breathe_fire);
            }
            Action::ToggleGhostRider => {
                self.player_ghost_rider = !self.player_ghost_rider;
                self.sync_hook_loops();
                self.push_toast("Superpowers", if self.player_ghost_rider { "GHOST RIDER ON!" } else { "Ghost Rider OFF" }, if self.player_ghost_rider { "Flaming player aura & blazing vehicle wheel trail active!" } else { "Flames extinguished." }, Duration::from_secs(4), self.player_ghost_rider);
            }
            Action::TogglePlayerForcefield => {
                self.player_forcefield = !self.player_forcefield;
                self.sync_hook_loops();
                self.push_toast("Superpowers", if self.player_forcefield { "Forcefield ON" } else { "Forcefield OFF" }, if self.player_forcefield { "Repelling all nearby NPCs & vehicles radially outward!" } else { "Forcefield deactivated." }, Duration::from_secs(3), self.player_forcefield);
            }
            Action::AdjustPlayerScale => {
                self.player_scale = ((self.player_scale + step_dir as f32 * 0.05) * 20.0).round() / 20.0;
                self.player_scale = self.player_scale.clamp(0.45, 2.00);
                let _ = hook::enqueue(MainThreadCmd::SetPlayerScale(self.player_scale));
            }
            Action::AdjustPlayerAlpha => {
                let next = (self.player_alpha as i32 + step_dir * 15).clamp(0, 255) as u8;
                if hook::enqueue(MainThreadCmd::SetPlayerAlpha(next)) {
                    self.player_alpha = next;
                } else {
                    self.push_toast("Entity Alpha", "Unavailable", "Main-thread hook unavailable or command queue full.", Duration::from_secs(3), false);
                }
            }
            Action::IgniteSelfOrNearby(nearby) => {
                if hook::enqueue(MainThreadCmd::IgniteSelfOrNearby { nearby }) {
                    self.push_toast("Superpowers", "IGNITE!", if nearby { "Ignited nearby NPCs within 32m!" } else { "Ignited player flame burst!" }, Duration::from_secs(3), true);
                }
            }
            Action::SkyLaunchParachute => {
                if hook::enqueue(MainThreadCmd::SkyLaunchParachute) {
                    self.push_toast("Skydiving", "SKY LAUNCH!", "Warped +180m high with forward glide velocity!", Duration::from_secs(3), true);
                }
            }
            Action::ToggleParachuteGlide => {
                self.player_parachute_glide = !self.player_parachute_glide;
                self.sync_hook_loops();
                self.push_toast("Skydiving", if self.player_parachute_glide { "Parachute Glide ON" } else { "Parachute Glide OFF" }, if self.player_parachute_glide { "Controlled aerodynamic glide while airborne (W speeds up)!" } else { "Freefall physics restored." }, Duration::from_secs(3), false);
            }
            Action::ToggleScubaDive => {
                self.player_scuba_dive = !self.player_scuba_dive;
                self.sync_hook_loops();
                self.push_toast("Underwater", if self.player_scuba_dive { "Scuba Deep Dive ON" } else { "Scuba Mode OFF" }, if self.player_scuba_dive { "Infinite oxygen + hold W underwater for jet dive propulsion!" } else { "Normal diving restored." }, Duration::from_secs(3), false);
            }
            Action::ToggleEagleEye => {
                if !self.player_eagle_eye && (!hook::is_installed() || (!crate::native_fitness::enabled(&self.rvas) && hook::survival_refill_available(&self.rvas) & hook::REFILL_FOCUS == 0)) {
                    self.push_toast("Focus", "Unavailable", "Native backend or special refill RVA, and game hook required.", Duration::from_secs(4), false);
                    return;
                }
                self.player_eagle_eye = !self.player_eagle_eye;
                self.sync_hook_loops();
                self.push_toast("Survival & Cores", if self.player_eagle_eye { "Infinite Eagle Eye ON" } else { "Eagle Eye Loop OFF" }, if self.player_eagle_eye { "Focus-only refill loop enabled." } else { "Normal special drain restored." }, Duration::from_secs(3), false);
            }
            Action::ToggleHandFlamePtfx => {
                self.player_hand_flame_ptfx = !self.player_hand_flame_ptfx;
                self.sync_hook_loops();
                self.push_toast("PTFX Trails", if self.player_hand_flame_ptfx { "Hand Flames ON" } else { "Hand Flames OFF" }, if self.player_hand_flame_ptfx { "Twin flame trails active on both hands!" } else { "Hand trails stopped." }, Duration::from_secs(3), false);
            }
            Action::MaxAllPlayerStats => {
                if hook::enqueue(MainThreadCmd::MaxAllPlayerStats) {
                    self.push_toast("Player Options", "Pending", "Survival refill queued; permanent fitness ranks unchanged.", Duration::from_secs(3), false);
                } else {
                    self.push_toast("Player Options", "Unavailable", "Hook unavailable or command queue full.", Duration::from_secs(4), false);
                }
            }
            Action::AdjustWardrobeSlot(slot) => {
                let idx = usize::from(slot).min(5);
                self.wardrobe_slots[idx] = ((self.wardrobe_slots[idx] as i32 + step_dir).rem_euclid(64)) as u32;
                let _ = hook::enqueue(MainThreadCmd::SetPedWardrobeSlot { slot, delta: step_dir });
            }
            Action::PlayerEmoteAction(kind) => {
                if hook::enqueue(MainThreadCmd::PlayerEmoteAction(kind)) {
                    let lbl = match kind {
                        0 => "Using nearest world scenario!",
                        1 => "Hands Up / Surrender pose!",
                        2 => "Guard / Watch stance!",
                        3 => "Stealth / Crouch stance engaged!",
                        4 => "Prone / Low Crawl engaged!",
                        5 => "Play Dead / Ragdoll drop!",
                        _ => "Cleared tasks & stood up cleanly.",
                    };
                    self.push_toast("Animations & Stances", "LIVE Action", lbl, Duration::from_secs(3), true);
                }
            }
            Action::RestrainNearestPed => {
                if hook::enqueue(MainThreadCmd::RestrainNearestPed) {
                    self.push_toast("Tactical Actions", "Restrained NPC", "Forced nearest NPC into surrender & locked in place!", Duration::from_secs(3), true);
                }
            }
            Action::ToggleCarryNearestPed => {
                if hook::enqueue(MainThreadCmd::ToggleCarryNearestPed) {
                    self.push_toast("Tactical Actions", "Body Carry", "Toggled carrying nearest NPC on shoulder!", Duration::from_secs(3), true);
                }
            }
            Action::SummonPetCompanion => {
                if self.live_peds.is_empty() {
                    self.rescan_live_peds(false);
                }
                let h = self.live_peds.first().map_or(0, |p| p.hash64);
                if hook::enqueue(MainThreadCmd::SummonPetCompanion { ped_hash64: h }) {
                    self.sync_hook_loops();
                    self.push_toast("Pet Companion", "Summoned!", "Summoned an invincible tamed companion ped to follow you!", Duration::from_secs(3), true);
                }
            }
            Action::ToggleRideNearestPed => {
                if hook::enqueue(MainThreadCmd::ToggleRideNearestPed) {
                    self.push_toast("AnimalRiding", "Mount / Dismount", "Toggled riding nearest ped (steer with WASD + Shift + Space)!", Duration::from_secs(4), true);
                }
            }
            Action::WarpToNearestTrain => {
                if hook::enqueue(MainThreadCmd::WarpToNearestTrain) {
                    self.push_toast("Rail Transport", "Warp To Train", "Scanned Metro rail pool & warped aboard nearest train/vehicle!", Duration::from_secs(3), true);
                }
            }
            Action::ToggleVehNeonChannel(ch) => {
                let idx = ch.min(3);
                self.veh_neon_channels[idx] = !self.veh_neon_channels[idx];
                self.veh_neon_enabled = self.veh_neon_channels.iter().any(|&b| b);
                let _ = hook::enqueue(MainThreadCmd::SetVehicleNeonChannels(self.veh_neon_channels));
                if self.veh_neon_enabled {
                    let _ = hook::enqueue(MainThreadCmd::SetVehicleNeonRgb(self.veh_neon_rgb));
                }
            }
            Action::ToggleVehExtra(extra_id) => {
                let bit = 1u32 << extra_id.min(31);
                let next_on = (self.veh_extras_mask & bit) == 0;
                if next_on {
                    self.veh_extras_mask |= bit;
                } else {
                    self.veh_extras_mask &= !bit;
                }
                let _ = hook::enqueue(MainThreadCmd::SetVehicleExtra { extra_id, enable: next_on });
                self.push_toast("Vehicle Extras", &format!("Extra #{extra_id}"), if next_on { "Installed / Enabled" } else { "Removed / Cleared" }, Duration::from_secs(2), next_on);
            }
            Action::AdjustVehGravity => {
                let next = ((self.veh_gravity_idx as i32 + step_dir).rem_euclid(VEH_GRAVITY_PRESETS.len() as i32)) as usize;
                let (g, lbl) = VEH_GRAVITY_PRESETS[next];
                if hook::enqueue(MainThreadCmd::SetVehicleGravityFloat(g)) {
                    self.veh_gravity_idx = next;
                    self.push_toast("Vehicle Physics", "Gravity requested", lbl, Duration::from_secs(2), false);
                } else {
                    self.push_toast("Vehicle Physics", "Unavailable", "Main-thread hook unavailable or command queue full.", Duration::from_secs(3), false);
                }
            }
            Action::AdjustVehMaxSpeed => {
                self.veh_max_speed = (self.veh_max_speed + step_dir as f32 * 10.0).clamp(20.0, 220.0);
                self.sync_hook_loops();
            }
            Action::AdjustVehSlamZ => {
                self.veh_slam_z = ((self.veh_slam_z + step_dir as f32 * 0.05) * 20.0).round() / 20.0;
                self.veh_slam_z = self.veh_slam_z.clamp(-0.35, 0.35);
                self.sync_hook_loops();
            }
            Action::ToggleVehSlipstream => {
                self.veh_slipstream = !self.veh_slipstream;
                self.sync_hook_loops();
                self.push_toast("Vehicle Handling", if self.veh_slipstream { "Slipstream ON" } else { "Slipstream OFF" }, if self.veh_slipstream { "Auto nitro surge when drafting closely behind traffic!" } else { "Slipstream disabled." }, Duration::from_secs(3), false);
            }
            Action::ToggleVehWheelFirePtfx => {
                self.veh_wheel_fire_ptfx = !self.veh_wheel_fire_ptfx;
                self.sync_hook_loops();
                self.push_toast("PTFX Trails", if self.veh_wheel_fire_ptfx { "Wheel Trails ON" } else { "Wheel Trails OFF" }, if self.veh_wheel_fire_ptfx { "Streaming rear wheel fire/steam trails while driving!" } else { "Wheel trails stopped." }, Duration::from_secs(3), false);
            }
            Action::ToggleVehTowMagnet => {
                if hook::enqueue(MainThreadCmd::ToggleVehicleTowMagnet) {
                    self.push_toast("Tow / Winch", "Tow Magnet", "Toggled magnetic tow hook on nearest vehicle behind you!", Duration::from_secs(3), true);
                }
            }
            Action::ToggleVehLockState => {
                self.veh_locked = !self.veh_locked;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleLockState(self.veh_locked));
                self.push_toast("Vehicle Security", if self.veh_locked { "Doors Locked" } else { "High-Security Unlocked!" }, if self.veh_locked { "Locked vehicle doors via veh_set_lock_flag." } else { "Unlocked vehicle doors via veh_set_lock_flag!" }, Duration::from_secs(3), !self.veh_locked);
            }
            Action::ToggleVehEnginePower => {
                self.veh_engine_on = !self.veh_engine_on;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleEnginePower(self.veh_engine_on));
                self.push_toast("Vehicle Engine", if self.veh_engine_on { "Engine ON" } else { "Engine OFF" }, "Called native veh_set_engine_flag_handle + bit 220!", Duration::from_secs(2), false);
            }
            Action::ToggleVehAlarm => {
                self.veh_alarm_on = !self.veh_alarm_on;
                let _ = hook::enqueue(MainThreadCmd::TriggerVehicleAlarm(self.veh_alarm_on));
            }
            Action::ToggleVehRadioMute => {
                let next = !self.veh_radio_muted;
                if hook::enqueue(MainThreadCmd::SetVehicleRadioMute(next)) {
                    self.veh_radio_muted = next;
                } else {
                    self.push_toast("Vehicle Radio", "Unavailable", "Main-thread hook unavailable or command queue full.", Duration::from_secs(4), false);
                }
            }
            Action::AdjustVehTintParam => {
                self.veh_tint_param = ((self.veh_tint_param + step_dir as f32 * 0.1) * 10.0).round() / 10.0;
                self.veh_tint_param = self.veh_tint_param.clamp(0.0, 1.0);
                let _ = hook::enqueue(MainThreadCmd::SetVehicleTintParam(self.veh_tint_param));
            }
            Action::AdjustVehAlpha => {
                let next = (self.veh_alpha as i32 + step_dir * 15).clamp(0, 255) as u8;
                if hook::enqueue(MainThreadCmd::SetVehicleAlpha(next)) {
                    self.veh_alpha = next;
                } else {
                    self.push_toast("Entity Alpha", "Unavailable", "Main-thread hook unavailable or command queue full.", Duration::from_secs(3), false);
                }
            }
            Action::VehicleDoorLatch(door_idx, open) => {
                let _ = hook::enqueue(MainThreadCmd::VehicleDoorLatch { door_idx, open });
                self.push_toast("Vehicle Doors", "Door Latch", &format!("Native veh_set_door_control(door={door_idx}, open={open})!"), Duration::from_secs(2), false);
            }
            Action::IgniteVehicleEngine => {
                if hook::enqueue(MainThreadCmd::IgniteVehicleEngine) {
                    self.push_toast("Vehicle Chaos", "Engine Ignited!", "Ignited engine bay flames!", Duration::from_secs(3), true);
                }
            }
            Action::CycleExplosionTag => {
                self.explosion_tag_idx = ((self.explosion_tag_idx as i32 + step_dir).rem_euclid(EXPLOSION_TAGS.len() as i32)) as usize;
                self.sync_hook_loops();
                let (_, lbl) = EXPLOSION_TAGS[self.explosion_tag_idx];
                self.push_toast("69-Tag Ordnance", "Explosion Type", lbl, Duration::from_secs(2), false);
            }
            Action::ToggleTriggerbot => {
                self.wep_triggerbot = !self.wep_triggerbot;
                self.sync_hook_loops();
                self.push_toast("Armory", if self.wep_triggerbot { "Triggerbot ON" } else { "Triggerbot OFF" }, if self.wep_triggerbot { "Hold RMB over any hostile ped to auto-strike!" } else { "Triggerbot disabled." }, Duration::from_secs(3), self.wep_triggerbot);
            }
            Action::ToggleTranqRounds => {
                self.wep_tranq_rounds = !self.wep_tranq_rounds;
                self.sync_hook_loops();
                self.push_toast("Armory", if self.wep_tranq_rounds { "Tranq Rounds ON" } else { "Tranq Rounds OFF" }, if self.wep_tranq_rounds { "LMB knocks out & surrenders aimed NPCs non-lethally!" } else { "Standard rounds restored." }, Duration::from_secs(3), self.wep_tranq_rounds);
            }
            Action::AdjustWeaponSoot => {
                self.wep_soot = ((self.wep_soot + step_dir as f32 * 0.1) * 10.0).round() / 10.0;
                self.wep_soot = self.wep_soot.clamp(0.0, 1.0);
                let _ = hook::enqueue(MainThreadCmd::SetWeaponWearChannels { soot: self.wep_soot, dirt: self.wep_dirt, rust: self.wep_rust });
            }
            Action::AdjustWeaponDirt => {
                self.wep_dirt = ((self.wep_dirt + step_dir as f32 * 0.1) * 10.0).round() / 10.0;
                self.wep_dirt = self.wep_dirt.clamp(0.0, 1.0);
                let _ = hook::enqueue(MainThreadCmd::SetWeaponWearChannels { soot: self.wep_soot, dirt: self.wep_dirt, rust: self.wep_rust });
            }
            Action::AdjustWeaponRust => {
                self.wep_rust = ((self.wep_rust + step_dir as f32 * 0.1) * 10.0).round() / 10.0;
                self.wep_rust = self.wep_rust.clamp(0.0, 1.0);
                let _ = hook::enqueue(MainThreadCmd::SetWeaponWearChannels { soot: self.wep_soot, dirt: self.wep_dirt, rust: self.wep_rust });
            }
            Action::ScanLiveAttachments => {
                self.rescan_live_attachments(false);
            }
            Action::EquipLiveAttachment(idx) => {
                if let Some(att) = self.live_attachments.get(idx).cloned() {
                    self.last_equipped_att_hash = att.item_hash32;
                    if hook::enqueue(MainThreadCmd::EquipWeaponAttachment {
                        item_hash32: att.item_hash32,
                        cat_hash32: att.cat_hash32,
                    }) {
                        let kind = if att.is_physical_comp { "3D Physical Mount" } else { "Catalog Mod" };
                        self.push_toast("Armory", kind, &format!("Equipped {} [{}]!", att.name, att.slot_kind), Duration::from_secs(3), true);
                    }
                }
            }
            Action::RemoveLiveAttachment(idx) => {
                let target_hash = if idx == usize::MAX {
                    self.last_equipped_att_hash
                } else {
                    self.live_attachments.get(idx).map_or(0, |a| a.item_hash32)
                };
                if target_hash != 0 && hook::enqueue(MainThreadCmd::RemoveWeaponAttachment { item_hash32: target_hash }) {
                    self.push_toast("Armory", "3D Component Detached", &format!("Detached component 0x{target_hash:08X} from active weapon!"), Duration::from_secs(3), true);
                }
            }
            Action::SetWaypointAhead => {
                if let Some(pos) = self.world.player_xyz {
                    let [fx, fy] = self.world.forward_xy.unwrap_or([0.0, 0.0]);
                    let len = fx.hypot(fy);
                    let (dx, dy) = if len > 0.01 {
                        (fx / len, fy / len)
                    } else {
                        let rad = self.world.heading_deg.to_radians();
                        (-rad.sin(), rad.cos())
                    };
                    let target = [pos[0] + dx * 120.0, pos[1] + dy * 120.0, pos[2]];
                    if hook::enqueue(MainThreadCmd::SetNewWaypoint(target)) {
                        self.push_toast("Metro GPS", "Waypoint Set", &format!("Plotted GPS marker at ({:.0}, {:.0})!", target[0], target[1]), Duration::from_secs(3), true);
                    }
                } else {
                    self.push_toast("Metro GPS", "Preview", "Waiting for live player coordinates.", Duration::from_secs(3), false);
                }
            }
            Action::SetWaypointPreset(idx) => {
                if let Some((name, c)) = METRO_LOCATIONS.get(idx) {
                    if hook::enqueue(MainThreadCmd::SetNewWaypoint(*c)) {
                        self.push_toast("Metro GPS", "Waypoint Set", &format!("Plotted GPS route to {name}!"), Duration::from_secs(3), true);
                    }
                }
            }
            Action::ClearWaypoint => {
                if hook::enqueue(MainThreadCmd::ClearWaypoint) {
                    self.push_toast("Metro GPS", "Waypoint Cleared", "Cleared active map/GPS waypoint.", Duration::from_secs(3), false);
                }
            }
            Action::ScanLiveOutfits => {
                self.rescan_live_outfits(false);
            }
            Action::ApplyLiveOutfit(idx) => {
                if let Some(o) = self.live_outfits.get(idx).cloned() {
                    self.active_outfit_idx = idx;
                    if hook::enqueue(MainThreadCmd::ApplyPedOutfitHandle(o.handle)) {
                        self.push_toast("Wardrobe", "MetaPed Outfit", &format!("Applied {} (0x{:08X})!", o.name, o.handle), Duration::from_secs(3), true);
                    }
                }
            }
            Action::CycleLiveOutfit => {
                if !self.live_outfits.is_empty() {
                    let len = self.live_outfits.len() as i32;
                    self.active_outfit_idx = ((self.active_outfit_idx as i32 + step_dir).rem_euclid(len)) as usize;
                    let o = self.live_outfits[self.active_outfit_idx].clone();
                    let _ = hook::enqueue(MainThreadCmd::ApplyPedOutfitHandle(o.handle));
                }
            }
            Action::BecomePlayerSkin(idx) => {
                if let Some(p) = self.live_peds.get(idx).cloned() {
                    if hook::enqueue(MainThreadCmd::SetPlayerSkinHash64(p.hash64)) {
                        self.push_toast(
                            "Skin Changer",
                            "Swapping Player Skin",
                            &format!("Requested {} (0x{:016X}); outfits refresh after confirmed swap.", p.name, p.hash64),
                            Duration::from_secs(4),
                            false,
                        );
                    }
                }
            }
            Action::RestoreOriginalSkin => {
                if hook::enqueue(MainThreadCmd::RestoreOriginalPlayerSkin) {
                    self.push_toast(
                        "Skin Changer",
                        "Restoring Original Skin",
                        "Original model restore requested.",
                        Duration::from_secs(3),
                        false,
                    );
                }
            }
            Action::CycleSkinFilter => {
                self.skin_filter_idx = ((self.skin_filter_idx as i32 + step_dir).rem_euclid(4)) as usize;
            }
            Action::ClearSkinSearch => {
                self.skin_search.clear();
                self.current_op = 0;
                self.clamp_selection(true);
            }
            Action::AdjustGpuFat | Action::AdjustGpuMuscle => {
                let delta = step_dir as f32 * 0.10;
                let edit = if matches!(action, Action::AdjustGpuFat) { hook::GpuSculptEdit::FatDelta(delta) } else { hook::GpuSculptEdit::MuscleDelta(delta) };
                if !hook::queue_gpu_sculpt(edit) {
                    self.push_toast("GPU Sculptor", "Unavailable", "Enable the experimental flags and map the upload RVAs.", Duration::from_secs(4), false);
                }
            }
            Action::ResetGpuSculptor => hook::reset_gpu_sculpt(),
            Action::InspectSkinningPlan => {
                if hook::queue_skinning_plan() {
                    self.push_toast("GPU Sculptor", "Pending", "Sample skeleton plan queued on main tick.", Duration::from_secs(3), false);
                } else {
                    self.push_toast("GPU Sculptor", "Unavailable", "Enable the experimental probe, map its getters and resume gameplay.", Duration::from_secs(5), false);
                }
            }
            Action::InspectSkinningRvas => {
                let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
                match self.rvas.skinning_preflight(base) {
                    Ok(report) => self.push_toast("GPU Sculptor", "Read-only RVA check", &report, Duration::from_secs(8), false),
                    Err(reason) => self.push_toast("GPU Sculptor", "Check unavailable", reason, Duration::from_secs(5), false),
                }
            }
            Action::AdjustBodyFat => {
                let _ = hook::enqueue(MainThreadCmd::Physique(hook::PhysiqueEdit::FatDelta(step_dir as f32 * 0.10)));
            }
            Action::AdjustBodyMuscle => {
                let _ = hook::enqueue(MainThreadCmd::Physique(hook::PhysiqueEdit::MuscleDelta(step_dir as f32 * 0.10)));
            }
            Action::AdjustBodyPhysiqueScale => {
                let _ = hook::enqueue(MainThreadCmd::Physique(hook::PhysiqueEdit::ScaleDelta(step_dir as f32 * 0.05)));
            }
            Action::ToggleLockPhysique => {
                let locked = hook::active_loop_mask_ex() & hook::LOOP_EX_LOCK_PHYSIQUE != 0;
                let _ = hook::enqueue(MainThreadCmd::Physique(hook::PhysiqueEdit::Lock(!locked)));
            }
            Action::ApplyPhysiqueQuickPreset(kind) => {
                let (fat, muscle, scale) = match kind {
                    0 => (-1.00f32, 0.00f32, 1.00f32),
                    1 => (-0.25, 0.75, 1.00),
                    2 => (-0.75, 1.25, 1.00),
                    3 => (0.20, 1.60, 1.05),
                    4 => (1.40, 0.00, 1.00),
                    _ => (0.85, 1.75, 1.25),
                };
                let _ = hook::enqueue(MainThreadCmd::Physique(hook::PhysiqueEdit::Quick { fat, muscle, scale }));
            }
            Action::CycleNativeBodyPreset => {
                let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
                let count = hook::physique_preset_count(base, &self.rvas);
                if count != 0 {
                    self.body_preset_idx = ((self.body_preset_idx.min(count - 1) as i32 + step_dir).rem_euclid(count as i32)) as usize;
                }
            }
            Action::ApplyNativeBodyPreset => {
                let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
                let count = hook::physique_preset_count(base, &self.rvas);
                if count != 0 {
                    let _ = hook::enqueue(MainThreadCmd::Physique(hook::PhysiqueEdit::Preset(self.body_preset_idx.min(count - 1))));
                }
            }
            Action::ResetBodyPhysique => {
                let _ = hook::enqueue(MainThreadCmd::Physique(hook::PhysiqueEdit::Reset));
            }
            Action::ToggleDisableAllNpcs => {
                self.disable_all_npcs = !self.disable_all_npcs;
                self.ped_density = if self.disable_all_npcs { 0.0 } else { 1.0 };
                self.decrease_peds = self.disable_all_npcs;
                self.sync_hook_loops();
                let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
                if !hook::enqueue(MainThreadCmd::SetPedDensity(self.ped_density)) && !hook::is_installed() {
                    let _ = trainer::direct_set_ped_density(base, &self.rvas, self.ped_density);
                }
                self.push_toast(
                    "Population",
                    if self.disable_all_npcs { "All NPCs Disabled" } else { "NPCs Restored" },
                    if self.disable_all_npcs {
                        "Ghost Town requested — 0.00x ped density; existing NPCs remain."
                    } else {
                        "Restored ped density to 1.00x."
                    },
                    Duration::from_secs(3),
                    self.disable_all_npcs,
                );
            }
            Action::ToggleDisableAllTraffic => {
                self.disable_all_traffic = !self.disable_all_traffic;
                self.veh_density = if self.disable_all_traffic { 0.0 } else { 1.0 };
                self.decrease_vehs = self.disable_all_traffic;
                self.sync_hook_loops();
                let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
                if !hook::enqueue(MainThreadCmd::SetVehDensity(self.veh_density)) && !hook::is_installed() {
                    let _ = trainer::direct_set_veh_density(base, &self.rvas, self.veh_density);
                }
                self.push_toast(
                    "Population",
                    if self.disable_all_traffic { "All Traffic Disabled" } else { "Traffic Restored" },
                    if self.disable_all_traffic {
                        "Empty Roads requested — 0.00x traffic density; existing cars remain."
                    } else {
                        "Restored traffic density to 1.00x."
                    },
                    Duration::from_secs(3),
                    self.disable_all_traffic,
                );
            }
            Action::AdjustLodScale => {
                if hook::lod_available(&self.rvas) {
                    let v = ((hook::active_lod_scale() + step_dir as f32 * 0.05) * 20.0).round() / 20.0;
                    let _ = hook::enqueue(MainThreadCmd::SetLodScale(v.clamp(0.10, 3.00)));
                }
            }
            Action::SetLodScalePreset(pct) => {
                if hook::lod_available(&self.rvas) {
                    let _ = hook::enqueue(MainThreadCmd::SetLodScale((f32::from(pct) / 100.0).clamp(0.10, 3.00)));
                }
            }
            Action::AdjustWeatherIntensity => {
                self.weather_intensity = ((self.weather_intensity + step_dir as f32 * 0.1) * 10.0).round() / 10.0;
                self.weather_intensity = self.weather_intensity.clamp(0.0, 2.0);
                let _ = hook::enqueue(MainThreadCmd::SetWeatherIntensity(self.weather_intensity));
            }
            Action::ToggleNativeNightVision => {
                self.native_nightvision = !self.native_nightvision;
                let _ = hook::enqueue(MainThreadCmd::SetNativeVisionFx { kind: 0, enable: self.native_nightvision });
                self.push_toast("Native Engine FX", if self.native_nightvision { "Night Vision ON" } else { "Night Vision OFF" }, "Called native gfx_set_nightvision_fx!", Duration::from_secs(3), self.native_nightvision);
            }
            Action::ToggleNativeThermalVision => {
                self.native_thermalvision = !self.native_thermalvision;
                let _ = hook::enqueue(MainThreadCmd::SetNativeVisionFx { kind: 1, enable: self.native_thermalvision });
                self.push_toast("Native Engine FX", if self.native_thermalvision { "Thermal FLIR ON" } else { "Thermal FLIR OFF" }, "Called native gfx_set_thermal_fx!", Duration::from_secs(3), self.native_thermalvision);
            }
            Action::LaunchFireworkShow => {
                if hook::enqueue(MainThreadCmd::LaunchFireworkShow) {
                    self.push_toast("Vice Sky Show", "FIREWORKS!", "Launched 6-burst EXP_TAG_FIREWORK (21) show above Metro!", Duration::from_secs(4), true);
                }
            }
            Action::AdjustCameraFov => {
                let base_fov = if self.cam_fov_deg <= 1.0 { 55.0 } else { self.cam_fov_deg };
                self.cam_fov_deg = (base_fov + step_dir as f32 * 5.0).clamp(35.0, 115.0);
                self.sync_hook_loops();
                let _ = hook::enqueue(MainThreadCmd::SetCameraFov(self.cam_fov_deg));
            }
            Action::ResetCameraFov => {
                self.cam_fov_deg = 0.0;
                let _ = hook::enqueue(MainThreadCmd::SetCameraFov(0.0));
                self.sync_hook_loops();
                self.push_toast("Camera FOV", "Unlocked", "Restored native Sandbox Engine dynamic camera FOV.", Duration::from_secs(3), false);
            }
            Action::SpoonerCycleAttachBone => {
                let cur = i32::from(hook::spooner_attach_bone());
                let next = (cur + step_dir).rem_euclid(SPOONER_ATTACH_BONES.len() as i32) as u8;
                let _ = hook::enqueue(MainThreadCmd::SpoonerSetAttachBone(next));
                let lbl = SPOONER_ATTACH_BONES[usize::from(next)];
                self.push_toast("Menya-Car Builder", "Attach Bone", lbl, Duration::from_secs(2), false);
            }
            Action::SpoonerAdjustSelectedAlpha => {
                self.spooner_sel_alpha = (self.spooner_sel_alpha as i32 + step_dir * 15).clamp(0, 255) as u8;
                let _ = hook::enqueue(MainThreadCmd::SpoonerSetSelectedAlpha(self.spooner_sel_alpha));
            }
            Action::SpoonerAdjustSelectedScale => {
                self.spooner_sel_scale = ((self.spooner_sel_scale + step_dir as f32 * 0.1) * 10.0).round() / 10.0;
                self.spooner_sel_scale = self.spooner_sel_scale.clamp(0.35, 3.0);
                let _ = hook::enqueue(MainThreadCmd::SpoonerSetSelectedScale(self.spooner_sel_scale));
            }
            Action::SpoonerToggleSelectedCollision => {
                self.push_toast("Object Spooner", "Unavailable", "Collision native not verified. Use Freeze Position to freeze physics.", Duration::from_secs(4), false);
            }
            Action::SpoonerDropPortal(mode) => {
                if hook::enqueue(MainThreadCmd::SpoonerDropPortal(mode)) {
                    let msg = match mode {
                        0 => "Dropped Teleporter Portal A at your current XYZ!",
                        1 => "Dropped Portal B — walk onto either portal to warp between A & B!",
                        _ => "Cleared both Teleporter Portals.",
                    };
                    self.push_toast("Spooner Portals", "LIVE", msg, Duration::from_secs(4), mode != 2);
                }
            }
            Action::SpoonerCycleTaskSeq => {
                self.spooner_task_seq_idx = ((self.spooner_task_seq_idx as i32 + step_dir).rem_euclid(SPOONER_TASK_SEQS.len() as i32)) as usize;
                let _ = hook::enqueue(MainThreadCmd::SpoonerStartPedTaskSequence(self.spooner_task_seq_idx as u8));
                let lbl = SPOONER_TASK_SEQS[self.spooner_task_seq_idx];
                self.push_toast("Spooner Ped AI", "Task Sequence", lbl, Duration::from_secs(3), self.spooner_task_seq_idx != 0);
            }

            // --- Settings ---
            Action::ApplyTheme(idx) => {
                if let Some(theme) = THEMES.get(idx) {
                    self.cfg.apply_theme(theme);
                    self.push_toast("Menyoo Themes", "Theme Applied", theme.name, Duration::from_secs(3), false);
                }
            }
            Action::ApplyCustomTheme(idx) => {
                if let Some(name) = self.custom_themes.get(idx).cloned() {
                    if trainer::load_custom_theme(&self.stuff_dir, &name, &mut self.cfg) {
                        self.push_toast("Menyoo Themes", "Custom Theme Loaded", &name, Duration::from_secs(3), true);
                    } else {
                        sound::play(MenuSound::Error);
                    }
                }
            }
            Action::AdjustColourR(t) => {
                let c = self.colour_mut(t);
                c.r = (c.r as i32 + step_dir * 5).rem_euclid(256) as u8;
            }
            Action::AdjustColourG(t) => {
                let c = self.colour_mut(t);
                c.g = (c.g as i32 + step_dir * 5).rem_euclid(256) as u8;
            }
            Action::AdjustColourB(t) => {
                let c = self.colour_mut(t);
                c.b = (c.b as i32 + step_dir * 5).rem_euclid(256) as u8;
            }
            Action::AdjustColourA(t) => {
                let c = self.colour_mut(t);
                c.a = (c.a as i32 + step_dir * 5).rem_euclid(256) as u8;
            }
            Action::ApplyPresetColour(t, idx) => {
                if let Some((_, rgb)) = PRESET_COLOURS.get(idx) {
                    let c = self.colour_mut(t);
                    c.r = rgb[0];
                    c.g = rgb[1];
                    c.b = rgb[2];
                }
            }
            Action::ToggleRainbow => {
                self.cfg.rainbow_mode = !self.cfg.rainbow_mode;
            }
            Action::SetFont(target, font) => match target {
                FontTarget::Title => self.cfg.font_title = font,
                FontTarget::Options => self.cfg.font_options = font,
                FontTarget::Selection => self.cfg.font_selection = font,
                FontTarget::Breaks => self.cfg.font_breaks = font,
            },
            Action::AdjustMenuPosX => {
                self.cfg.menu_pos_x = (self.cfg.menu_pos_x + step_dir as f32 * 0.01).clamp(-0.055, 0.72);
            }
            Action::AdjustMenuPosY => {
                self.cfg.menu_pos_y = (self.cfg.menu_pos_y + step_dir as f32 * 0.01).clamp(-0.065, 0.55);
            }
            Action::ResetMenuPos => {
                self.cfg.menu_pos_x = 0.0;
                self.cfg.menu_pos_y = 0.0;
            }
            Action::ToggleGradients => self.cfg.gradients = !self.cfg.gradients,
            Action::ToggleTitleboxGlobe => self.cfg.titlebox_globe = !self.cfg.titlebox_globe,
            Action::ToggleThinLine => self.cfg.thin_line_over_footer = !self.cfg.thin_line_over_footer,
            Action::ToggleCentreTitle => self.cfg.centre_title = !self.cfg.centre_title,
            Action::ToggleCentreOptions => self.cfg.centre_options = !self.cfg.centre_options,
            Action::ToggleCentreBreaks => self.cfg.centre_breaks = !self.cfg.centre_breaks,
            Action::ToggleMouseSupport => self.cfg.mouse_support = !self.cfg.mouse_support,
            Action::ToggleCategoryBanners => self.cfg.category_banners = !self.cfg.category_banners,
            Action::ToggleShowPreviews => {
                self.cfg.show_previews = !self.cfg.show_previews;
                self.push_toast(
                    "Menyoo Previews",
                    if self.cfg.show_previews { "PNG Cards ON" } else { "PNG Cards OFF" },
                    if self.cfg.show_previews {
                        "Showing floating PNG preview cards beside menu."
                    } else {
                        "Floating item preview cards hidden."
                    },
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::SnapLivePreview => {
                let (folder, slug) = match self.current_sub {
                    SubmenuId::VehicleSpawner | SubmenuId::VehicleCustoms | SubmenuId::SavedVehicles => {
                        let cur_veh = self.world.current_veh_ptr;
                        let hash = if cur_veh > 0x10000
                            && let Some(mi) = trainer::safe_read::<u64>((cur_veh + 0x20) as usize)
                            && mi > 0x10000
                        {
                            trainer::safe_read::<u64>((mi + 0x60) as usize).unwrap_or(0)
                        } else {
                            0
                        };
                        let name_slug = self
                            .live_vehicles
                            .iter()
                            .find(|v| hash != 0 && v.hash64 == hash)
                            .map(|v| slugify(&v.name))
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| {
                                if hash != 0 {
                                    format!("{hash:016x}")
                                } else {
                                    "live_vehicle_snap".into()
                                }
                            });
                        ("vehicles", name_slug)
                    }
                    SubmenuId::WeaponOptions => ("weapons", "live_weapon_snap".into()),
                    SubmenuId::PedSpawner | SubmenuId::WardrobeOutfits => {
                        ("peds", format!("outfit_seed_{}", self.wardrobe_seed))
                    }
                    SubmenuId::ObjectSpooner | SubmenuId::SpoonerDatabase => ("props", "live_prop_snap".into()),
                    _ => ("vehicles", "live_snap".into()),
                };
                let dst = self
                    .stuff_dir
                    .join("Previews")
                    .join(folder)
                    .join(format!("{slug}.png"));
                super::gpu::request_preview_snap(dst);
                self.push_toast(
                    "Preview Snapper",
                    "320x180 PNG",
                    &format!("Captured Previews/{folder}/{slug}.png!"),
                    Duration::from_secs(4),
                    true,
                );
            }
            Action::ToggleQuickHotkeys => self.cfg.quick_hotkeys = !self.cfg.quick_hotkeys,
            Action::CycleOpenKey => {
                let cur = OPEN_KEYS
                    .iter()
                    .position(|&(_, vk)| vk == self.cfg.open_key_vk)
                    .unwrap_or(0);
                let next = ((cur as i32 + step_dir).rem_euclid(OPEN_KEYS.len() as i32)) as usize;
                self.cfg.open_key_vk = OPEN_KEYS[next].1;
                self.sync_bridge();
            }
            Action::RebindFreeCam(slot) => {
                if step_dir == 0 {
                    // Enter/Select: enter live "Press any key..." capture mode!
                    self.pending_rebind = Some(slot);
                    BRIDGE.awaiting_rebind.store(true, Ordering::Relaxed);
                    let label = Self::freecam_slot_name(slot);
                    self.push_toast(
                        "FreeCam Keybinds",
                        label,
                        "Press any key to bind (Esc = Cancel, Backspace = Unbind)...",
                        Duration::from_secs(4),
                        false,
                    );
                } else {
                    let cur_vk = self.freecam_vk(slot);
                    let idx = FREECAM_CYCLE_KEYS
                        .iter()
                        .position(|&k| k == cur_vk)
                        .unwrap_or(0);
                    let next = ((idx as i32 + step_dir)
                        .rem_euclid(FREECAM_CYCLE_KEYS.len() as i32)) as usize;
                    let new_vk = FREECAM_CYCLE_KEYS[next];
                    self.set_freecam_vk(slot, new_vk);
                    self.sync_bridge();
                    if self.cfg.sync_with_config {
                        let _ = self.cfg.save(&self.stuff_dir);
                    }
                }
            }
            Action::ApplyFreeCamPreset(preset) => {
                let (name, binds): (&str, [u8; 7]) = match preset {
                    1 => ("ZQSD (AZERTY)", [0x5A, 0x53, 0x51, 0x44, 0x20, 0x11, 0x10]),
                    2 => ("WASD + E/Q Vertical", [0x57, 0x53, 0x41, 0x44, 0x45, 0x51, 0x10]),
                    3 => ("Arrow Keys + PgUp/PgDn", [0x26, 0x28, 0x25, 0x27, 0x21, 0x22, 0x10]),
                    4 => ("Numpad Flight", [0x68, 0x62, 0x64, 0x66, 0x69, 0x63, 0x6B]),
                    _ => ("WASD (QWERTY)", [0x57, 0x53, 0x41, 0x44, 0x20, 0x11, 0x10]),
                };
                self.cfg.freecam_fwd_vk = binds[0];
                self.cfg.freecam_back_vk = binds[1];
                self.cfg.freecam_left_vk = binds[2];
                self.cfg.freecam_right_vk = binds[3];
                self.cfg.freecam_up_vk = binds[4];
                self.cfg.freecam_down_vk = binds[5];
                self.cfg.freecam_turbo_vk = binds[6];
                self.pending_rebind = None;
                self.sync_bridge();
                if self.cfg.sync_with_config {
                    let _ = self.cfg.save(&self.stuff_dir);
                }
                self.push_toast(
                    "FreeCam Keybinds",
                    name,
                    "Applied preset and saved to menyooConfig.ini.",
                    Duration::from_secs(3),
                    true,
                );
            }
            Action::ResetFreeCamBinds => {
                self.cfg.freecam_fwd_vk = 0x57;
                self.cfg.freecam_back_vk = 0x53;
                self.cfg.freecam_left_vk = 0x41;
                self.cfg.freecam_right_vk = 0x44;
                self.cfg.freecam_up_vk = 0x20;
                self.cfg.freecam_down_vk = 0x11;
                self.cfg.freecam_turbo_vk = 0x10;
                self.cfg.freecam_toggle_vk = 0x00;
                self.pending_rebind = None;
                self.sync_bridge();
                if self.cfg.sync_with_config {
                    let _ = self.cfg.save(&self.stuff_dir);
                }
                self.push_toast(
                    "FreeCam Keybinds",
                    "Reset",
                    "Restored WASD + Space/Ctrl + Shift defaults.",
                    Duration::from_secs(3),
                    true,
                );
            }
            Action::ToggleFirstPerson => {
                self.first_person_mode = !self.first_person_mode;
                if self.first_person_mode {
                    self.detached_cam_mode = false;
                }
                self.sync_hook_loops();
                self.push_toast(
                    "First-Person Mode",
                    if self.first_person_mode { "ON" } else { "OFF" },
                    if self.first_person_mode {
                        "Live First-Person POV active (on foot & in vehicles)!"
                    } else {
                        "Camera override disabled; resume gameplay for engine restoration."
                    },
                    Duration::from_secs(3),
                    self.first_person_mode,
                );
            }
            Action::ToggleFpHidePed => {
                self.fp_hide_ped = !self.fp_hide_ped;
                self.sync_hook_loops();
            }
            Action::AdjustFpEyeZ => {
                self.fp_eye_z = (self.fp_eye_z + step_dir as f32 * 0.02).clamp(0.25, 1.35);
                self.sync_hook_loops();
            }
            Action::AdjustFpFwdOff => {
                self.fp_fwd_off = (self.fp_fwd_off + step_dir as f32 * 0.02).clamp(-0.35, 0.85);
                self.sync_hook_loops();
            }
            Action::AdjustFpFov => {
                self.fp_fov_deg = (self.fp_fov_deg + step_dir as f32 * 2.0).clamp(50.0, 115.0);
                self.sync_hook_loops();
            }
            Action::CycleFpVehMode => {
                self.fp_veh_mode = ((self.fp_veh_mode as i32 + step_dir).rem_euclid(3)) as u32;
                self.sync_hook_loops();
            }
            Action::ResetFirstPersonSettings => {
                self.fp_eye_z = 0.66;
                self.fp_fwd_off = 0.14;
                self.fp_fov_deg = 82.0;
                self.fp_hide_ped = true;
                self.fp_veh_mode = 0;
                self.sync_hook_loops();
                self.push_toast(
                    "First-Person Mode",
                    "Reset",
                    "Restored 82 deg FOV, +0.66m eye height & Driver Seat POV.",
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::ToggleDetachedCam => {
                self.detached_cam_mode = !self.detached_cam_mode;
                if self.detached_cam_mode {
                    self.first_person_mode = false;
                    if self.freecam_enabled {
                        self.freecam_enabled = false;
                    }
                    hook::reset_detached_cam_seed();
                }
                self.sync_hook_loops();
                self.push_toast(
                    "Photo / Drone Cam",
                    if self.detached_cam_mode { "Detached ON" } else { "OFF" },
                    if self.detached_cam_mode {
                        "Camera detached! Fly freely using your FreeCam Keybinds."
                    } else {
                        "Camera override disabled; resume gameplay for engine restoration."
                    },
                    Duration::from_secs(3),
                    self.detached_cam_mode,
                );
            }
            Action::TeleportPlayerToPhotoCam => {
                if let Some(pos) = hook::detached_cam_pos() {
                    if hook::enqueue(MainThreadCmd::Teleport(pos)) {
                        self.push_toast("Photo / Drone Cam", "Warp Pending", "Camera position warp queued.", Duration::from_secs(3), false);
                    } else {
                        self.push_toast("Photo / Drone Cam", "Warp Failed", "Main-thread hook unavailable or command queue full.", Duration::from_secs(4), false);
                    }
                } else {
                    self.push_toast("Photo / Drone Cam", "Not Active", "Enable Detached Photo / Drone Cam first.", Duration::from_secs(3), false);
                }
            }
            Action::ToggleMayhemTraffic => {
                self.mayhem_traffic = !self.mayhem_traffic;
                self.sync_hook_loops();
                self.push_toast(
                    "Traffic Chaos",
                    if self.mayhem_traffic { "Mayhem ON!" } else { "Mayhem OFF" },
                    if self.mayhem_traffic {
                        "Nearby NPC traffic is flooring it!"
                    } else {
                        "Restored normal street traffic."
                    },
                    Duration::from_secs(3),
                    self.mayhem_traffic,
                );
            }
            Action::LaunchLookedAtVehicle => {
                hook::enqueue(MainThreadCmd::LaunchLookedAtVehicle);
                self.push_toast("Vehicle Chaos", "Launched!", "Blasted looked-at car skyward!", Duration::from_secs(2), true);
            }
            Action::ExplodeLookedAtVehicle => {
                hook::enqueue(MainThreadCmd::ExplodeLookedAtVehicle);
                self.push_toast("Vehicle Chaos", "Detonated!", "Exploded looked-at car!", Duration::from_secs(2), true);
            }
            Action::StealNearestVehicle => {
                hook::enqueue(MainThreadCmd::StealNearestVehicle);
                self.push_toast("Vehicle", "Instant Steal", "Warped into nearest vehicle driver seat!", Duration::from_secs(2), true);
            }
            Action::HulkGroundSlamNow => {
                hook::enqueue(MainThreadCmd::HulkGroundSlam);
                self.push_toast("Superpowers", "Hulk Slam!", "Unleashed 44m shockwave & perimeter blast!", Duration::from_secs(3), true);
            }
            Action::ToggleHulkSlamLoop => {
                self.hulk_slam_loop = !self.hulk_slam_loop;
                self.sync_hook_loops();
                self.push_toast(
                    "Superpowers",
                    if self.hulk_slam_loop { "Hulk Slam ON" } else { "Hulk Slam OFF" },
                    if self.hulk_slam_loop { "Press Space+E or LB+X to slam anytime!" } else { "Disabled Hulk Slam hotkey." },
                    Duration::from_secs(3),
                    self.hulk_slam_loop,
                );
            }
            Action::ToggleGrapplePull => {
                self.grapple_pull_mode = !self.grapple_pull_mode;
                self.sync_hook_loops();
                self.push_toast(
                    "Superpowers",
                    if self.grapple_pull_mode { "Grapple ON" } else { "Grapple OFF" },
                    if self.grapple_pull_mode { "Hold G or LB+RB to zip along crosshair!" } else { "Disabled Grapple Pull." },
                    Duration::from_secs(3),
                    self.grapple_pull_mode,
                );
            }
            Action::OrbitalStrikeAtCrosshair => {
                hook::enqueue(MainThreadCmd::OrbitalStrikeAtCrosshair);
                self.push_toast("Orbital Cannon", "Strike Fired!", "5-stage sky-to-ground beam incoming!", Duration::from_secs(3), true);
            }
            Action::ToggleFreezeWorldPhoto => {
                if !self.freeze_world_photo && (self.freecam_enabled || self.veh_frozen || hook::local_freeze_teardown_pending()) {
                    self.push_toast("Photo Mode", "Unavailable", "Release No-Clip and Vehicle Freeze; resume gameplay first.", Duration::from_secs(4), false);
                    return;
                }
                if !self.freeze_world_photo && (!hook::is_installed() || self.rvas.fn_phys_freeze == 0 || self.rvas.fn_phys_unfreeze == 0) {
                    self.push_toast("Photo Mode", "Unavailable", "Main-thread hook and freeze/unfreeze RVAs required.", Duration::from_secs(4), false);
                    return;
                }
                self.freeze_world_photo = !self.freeze_world_photo;
                self.sync_hook_loops();
                self.push_toast(
                    "Photo Mode",
                    if self.freeze_world_photo { "Freeze requested" } else { "Release requested" },
                    if self.freeze_world_photo {
                        "Game thread will freeze tracked nearby NPCs and traffic."
                    } else {
                        "Waiting for recorded entities and original clock state to be restored."
                    },
                    Duration::from_secs(3),
                    self.freeze_world_photo,
                );
            }
            Action::ToggleSoundEnabled => {
                self.cfg.sound_enabled = !self.cfg.sound_enabled;
                sound::set_enabled(self.cfg.sound_enabled);
            }
            Action::AdjustSoundVolume => {
                self.cfg.sound_volume = (self.cfg.sound_volume as i32 + step_dir * 5).clamp(0, 100) as u32;
                sound::set_volume(self.cfg.sound_volume);
            }
            Action::TestSound(cue) => {
                sound::play(cue);
            }
            Action::ReloadCustomSounds => {
                sound::load_custom_bank(&self.stuff_dir.join("Sounds"));
                self.push_toast(
                    "Menyoo Audio",
                    "Sound Bank",
                    "Scanned menyooStuff/Sounds/*.wav",
                    Duration::from_secs(3),
                    true,
                );
            }
            Action::ToggleSyncConfig => {
                self.cfg.sync_with_config = !self.cfg.sync_with_config;
                let _ = self.cfg.save(&self.stuff_dir);
            }
            Action::SaveConfigNow => match self.cfg.save(&self.stuff_dir) {
                Ok(_) => self.push_toast(
                    "",
                    "",
                    "Saved menyooConfig.ini — faster than Engine announcing Sandbox Engine PC.",
                    Duration::from_secs(4),
                    true,
                ),
                Err(_) => sound::play(MenuSound::Error),
            },
            Action::ResetMenuSettings => {
                self.cfg = MenyooConfig::default();
                sound::set_enabled(self.cfg.sound_enabled);
                sound::set_volume(self.cfg.sound_volume);
                self.sync_bridge();
                self.push_toast("", "", "Restored exact 1:1 Menyoo Classic Cyan defaults.", Duration::from_secs(3), true);
            }
        }
    }
    fn pick_humanoid_ped_hash(&self, skip: usize) -> u64 {
        let humanoids: Vec<u64> = self
            .live_peds
            .iter()
            .filter(|p| !p.name.contains("Wildlife / Animal"))
            .map(|p| p.hash64)
            .collect();
        if !humanoids.is_empty() {
            return humanoids[skip % humanoids.len()];
        }
        self.live_peds
            .get(skip)
            .or_else(|| self.live_peds.first())
            .map_or(0, |p| p.hash64)
    }

    fn push_live_clock_time(&self, h: i32, m: i32, s: i32) {
        if !hook::enqueue(MainThreadCmd::SetClockTime {
            hour: h,
            minute: m,
            second: s,
        }) && !hook::is_installed() {
            let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
            let _ = trainer::direct_set_clock_time(base, &self.rvas, h, m, s);
        }
    }
}

/// Returns current local wall-clock `(hour, minute, second)` via Win32 `GetLocalTime`.
fn local_hms() -> (i32, i32, i32) {
    #[repr(C)]
    #[derive(Default)]
    struct SystemTimeWin {
        year: u16,
        month: u16,
        dow: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        ms: u16,
    }
    unsafe extern "system" {
        fn GetLocalTime(st: *mut SystemTimeWin);
    }
    let mut st = SystemTimeWin::default();
    // SAFETY: plain Win32 local-time struct fill.
    unsafe { GetLocalTime(&mut st) };
    (i32::from(st.hour), i32::from(st.minute), i32::from(st.second))
}

fn parse_env_tint() -> Option<[u8; 3]> {
    let raw = std::env::var("MENYOO_DX12_AMBIENT_TINT").ok()?;
    let v: Vec<f32> = raw
        .split(',')
        .filter_map(|s| s.trim().parse::<f32>().ok())
        .collect();
    if let [r, g, b] = v[..] {
        Some([
            (r.clamp(0.0, 1.0) * 255.0).round() as u8,
            (g.clamp(0.0, 1.0) * 255.0).round() as u8,
            (b.clamp(0.0, 1.0) * 255.0).round() as u8,
        ])
    } else {
        None
    }
}

fn parse_env_shade() -> Option<(f32, f32)> {
    let raw = std::env::var("MENYOO_DX12_AMBIENT_SHADE").ok()?;
    let mut parts = raw.split(',').filter_map(|s| s.trim().parse::<f32>().ok());
    let s = parts.next()?;
    let r = parts.next()?;
    Some((s.clamp(0.0, 2.5), r.clamp(0.1, 3.0)))
}

fn hsv_to_rgb(h: f32, s: f32, v: f32) -> (u8, u8, u8) {
    let c = v * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = v - c;
    let (r, g, b) = match (h as i32).rem_euclid(360) {
        0..=59 => (c, x, 0.0),
        60..=119 => (x, c, 0.0),
        120..=179 => (0.0, c, x),
        180..=239 => (0.0, x, c),
        240..=299 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    (
        ((r + m) * 255.0).round() as u8,
        ((g + m) * 255.0).round() as u8,
        ((b + m) * 255.0).round() as u8,
    )
}

#[cfg(test)]
mod cash_menu_tests {
    use super::*;

    #[test]
    fn cash_menu_uses_only_game_owned_grants_and_read_only_bank_balance() {
        let mut state = MenyooState::new();
        state.current_sub = SubmenuId::CashEditor;
        for (index, amount) in CASH_AMOUNTS.into_iter().enumerate() {
            state.cash_amount_index = index;
            let items = state.build_items();
            let grants: Vec<i64> = items.iter().filter_map(|item| match item.action {
                Action::FitnessNative(crate::native_fitness::FitnessAction::GrantCash(amount)) => Some(amount),
                _ => None,
            }).collect();
            assert_eq!(grants, vec![amount]);
            assert!(items.iter().all(|item| !item.label.contains("(Direct)")));
            for label in ["Bank", "Safehouse Stash"] {
                let item = items.iter().find(|item| item.label == label).expect("read-only balance");
                assert!(matches!(item.action, Action::None));
            }
        }
    }
}
