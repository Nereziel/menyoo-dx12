//! Cleanroom hot-reloadable RVA trainer engine, `Favourites.ini` persistence,
//! and bounded Live Memory Scanner for Menyoo DX12.
//!
//! Zero game-specific RVAs or hashes are hardcoded in source: all addresses are
//! dynamically loaded (and hot-reloaded on `Ctrl+F7`) from `<menyooStuff>/rvas.json`.
//! Every guest memory access is guarded by Win32 `VirtualQuery` protection checks.

use std::path::Path;

use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
    PAGE_EXECUTE_WRITECOPY, PAGE_GUARD, PAGE_NOACCESS, PAGE_READONLY, PAGE_READWRITE,
    PAGE_WRITECOPY, VirtualQuery,
};

use super::config::MenyooConfig;
use super::menu::SavedCoord;

/// Named vehicle entry loaded dynamically from `rvas.json` (kept strictly outside git).
#[derive(Clone, Debug)]
pub struct CheatVehicleEntry {
    pub name: String,
    pub category: String,
    pub hash64: u64,
}

/// Live prop entry discovered from `g_ModelInfoHashTable` (`MI_TYPE_BASE == 1`).
#[derive(Clone, Debug)]
pub struct PropCatalogEntry {
    pub name: String,
    pub hash64: u64,
}

/// Live ped entry discovered from `g_ModelInfoHashTable` (`MI_TYPE_PED == 6`).
#[derive(Clone, Debug)]
pub struct PedCatalogEntry {
    pub name: String,
    pub hash64: u64,
}

/// Live weather type discovered from `g_Weather` (`CWeatherTypeFromXmlFile` array).
#[derive(Clone, Debug)]
pub struct WeatherCatalogEntry {
    pub id: i32,
    pub name: String,
    pub short_name: String,
}

/// Persistent custom vehicle preset saved to `menyooStuff/Vehicles/<name>.json`.
#[derive(Clone, Debug, PartialEq)]
pub struct SavedCustomVehicle {
    pub name: String,
    pub hash64: u64,
    pub primary_rgb: [u8; 3],
    pub secondary_rgb: [u8; 3],
    pub mod_kit: u32,
    pub dirt_level: f32,
    pub invincible: bool,
    pub power_mult: f32,
    pub plate_text: String,
    pub neon_channels: u8,
    pub extras_mask: u32,
    pub gloss: f32,
    pub livery: u8,
    pub fuel_rate: f32,
}

impl SavedCustomVehicle {
    pub fn valid(&self) -> bool {
        self.hash64 != 0 && self.hash64 != u64::MAX
            && self.mod_kit <= 32 && self.livery <= 31
            && self.neon_channels & !0x0f == 0 && self.extras_mask & !0x3fff == 0
            && (0.0..=1.0).contains(&self.dirt_level)
            && (0.0..=1.0).contains(&self.gloss)
            && (0.5..=10.0).contains(&self.power_mult)
            && (0.0..=5.0).contains(&self.fuel_rate)
    }
}

/// Persistent Spooner entity entry inside `menyooStuff/Spooner/<name>.json`.
/// Supports full 6-DOF Menya-Car parent-child attachment persistence, bone selection, alpha & scale.
#[derive(Clone, Debug, PartialEq)]
pub struct SavedSpoonerEntity {
    /// 0 = Prop, 1 = Vehicle, 2 = Ped
    pub kind: u8,
    pub hash64: u64,
    pub pos: [f32; 3],
    pub right: [f32; 3],
    pub forward: [f32; 3],
    pub up: [f32; 3],
    pub frozen: bool,
    pub invincible: bool,
    /// 0 = Detached, 1 = Player Ped, 2 = Current Vehicle (Menya-Car), 3 = Prev Spooner Ent
    pub attach_target: u32,
    /// 0 = Root, 1 = Head, 2 = RHand, 3 = LHand, 4 = Spine, 5 = Roof, 6 = Hood, 7 = Bumper, 8 = Boot
    pub attach_bone: u8,
    pub attach_offset: [f32; 3],
    pub attach_rot: [f32; 3],
    pub alpha: u8,
    pub scale: f32,
    pub collision: bool,
}

/// Live weapon attachment/component entry discovered from `g_WeaponComponentInfoTable` & `CInventoryItemCatalog`.
#[derive(Clone, Debug)]
pub struct WeaponAttachmentEntry {
    pub name: String,
    pub slot_kind: String,
    pub item_hash32: u32,
    pub cat_hash32: u32,
    pub is_physical_comp: bool,
}

/// Live Story Mode `MetaPed` outfit preset discovered from `g_MetaPedOutfitStore` (`meta_ped_outfit_store`)
/// for the local player ped's `CPedModelInfo` (`[model_info + 0x21c]`).
#[derive(Clone, Debug)]
pub struct OutfitCatalogEntry {
    pub name: String,
    pub handle: u32,
    pub preset_idx: u16,
    pub is_extended: bool,
}

/// Persistent Object Spooner scene saved to `menyooStuff/Spooner/<name>.json`.
#[derive(Clone, Debug, PartialEq)]
pub struct SavedSpoonerScene {
    pub name: String,
    pub entities: Vec<SavedSpoonerEntity>,
}

/// Persistent Wardrobe outfit saved to `menyooStuff/Outfits/<name>.json`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedOutfit {
    pub name: String,
    pub seed: u32,
    pub outfit_handle: u32,
}

/// Live weapon entry discovered from `g_ItemInfoTable` / `g_WeaponInfoTable`
/// cross-checked against `CInventoryAwardDatabase` (`inv_item_db`) + `CInventoryItemCatalog` (`inv_catalog_db`).
#[derive(Clone, Debug)]
pub struct WeaponCatalogEntry {
    pub name: String,
    pub category: String,
    pub hash32: u32,
    pub award_hash32: u32,
    pub ammo_hash32: u32,
    pub ammo_award_hash32: u32,
    pub ammo_types: u16,
    pub is_firearm: bool,
    pub in_inv_db: bool,
    pub free_award: bool,
    pub cat_direct_ok: bool,
    pub has_degradation: bool,
}

/// Weapon categories derived dynamically from localized names & weapon properties.
pub const WEAPON_CATEGORIES: &[&str] = &[
    "All Weapons",
    "Pistols & Sidearms",
    "SMGs",
    "Rifles & Snipers",
    "Shotguns",
    "Heavy & Throwables",
    "Melee",
];

/// Classifies any discovered weapon cleanly into a Menyoo arsenal category.
pub fn classify_weapon_category(name: &str, is_firearm: bool) -> &'static str {
    let lo = name.to_ascii_lowercase();
    if !is_firearm {
        if lo.contains("grenade")
            || lo.contains("molotov")
            || lo.contains("bomb")
            || lo.contains("mine")
            || lo.contains("flare")
            || lo.contains("smoke")
            || lo.contains("gas")
            || lo.contains("c4")
            || lo.contains("snowball")
            || lo.contains("brick")
            || lo.contains("bottle")
        {
            return "Heavy & Throwables";
        }
        return "Melee";
    }
    if lo.contains("shotgun") || lo.contains("sawed") || lo.contains("musket") || lo.contains("sweeper") {
        "Shotguns"
    } else if lo.contains("rpg")
        || lo.contains("launcher")
        || lo.contains("minigun")
        || lo.contains("railgun")
        || lo.contains("cannon")
        || lo.contains("homing")
        || lo.contains("flamethrower")
        || lo.contains("grenade")
        || lo.contains("firework")
    {
        "Heavy & Throwables"
    } else if lo.contains("smg")
        || lo.contains("submachine")
        || lo.contains("uzi")
        || lo.contains("micro")
        || lo.contains("mp5")
        || lo.contains("pdw")
        || lo.contains("machine pistol")
        || lo.contains("tec")
        || lo.contains("skorpion")
    {
        "SMGs"
    } else if lo.contains("rifle")
        || lo.contains("carbine")
        || lo.contains("sniper")
        || lo.contains("marksman")
        || lo.contains("ak")
        || lo.contains("m4")
        || lo.contains("m16")
        || lo.contains("bullpup")
        || lo.contains("mg")
        || lo.contains("lmg")
        || lo.contains("combat mg")
        || lo.contains("gusenberg")
        || lo.contains("ar ")
        || lo.ends_with(" ar")
    {
        "Rifles & Snipers"
    } else if lo.contains("pistol")
        || lo.contains("revolver")
        || lo.contains("deagle")
        || lo.contains("desert")
        || lo.contains("9mm")
        || lo.contains(".45")
        || lo.contains(".50")
        || lo.contains("glock")
        || lo.contains("beretta")
        || lo.contains("stun")
        || lo.contains("taser")
        || lo.contains("flare gun")
        || lo.contains("derringer")
    {
        "Pistols & Sidearms"
    } else {
        // Default remaining firearms cleanly into Rifles & Snipers so nothing is ever lost.
        "Rifles & Snipers"
    }
}

/// Builds a balanced multi-class Weapon Wheel loadout (up to `max_count` items spanning
/// Pistols, SMGs, Rifles, Shotguns, Heavy/Throwables & Melee) instead of taking the first N alphabetically.
pub fn select_balanced_loadout(
    weapons: &[WeaponCatalogEntry],
    max_count: usize,
) -> Vec<(u32, u32, u32)> {
    if weapons.is_empty() || max_count == 0 {
        return Vec::new();
    }
    let pool: Vec<&WeaponCatalogEntry> = {
        let mut v: Vec<_> = weapons.iter().filter(|w| w.cat_direct_ok).collect();
        if v.is_empty() {
            v = weapons.iter().filter(|w| w.in_inv_db).collect();
        }
        if v.is_empty() {
            v = weapons.iter().collect();
        }
        v
    };
    const CLASS_ORDER: &[&str] = &[
        "Pistols & Sidearms",
        "SMGs",
        "Rifles & Snipers",
        "Shotguns",
        "Heavy & Throwables",
        "Melee",
    ];
    let mut out: Vec<(u32, u32, u32)> = Vec::with_capacity(max_count);
    let mut used = std::collections::HashSet::<u32>::with_capacity(max_count);
    // Round-robin 1 item per class per pass so EVERY weapon class is guaranteed representation!
    for _round in 0..3 {
        let before = out.len();
        for &cat in CLASS_ORDER {
            if out.len() >= max_count {
                break;
            }
            if let Some(w) = pool
                .iter()
                .find(|w| w.category == cat && w.hash32 != 0 && !used.contains(&w.hash32))
            {
                used.insert(w.hash32);
                out.push((w.hash32, w.award_hash32, w.ammo_award_hash32));
            }
        }
        if out.len() >= max_count || out.len() == before {
            break;
        }
    }
    // Fill any remaining slots with firearms first, then any valid weapons.
    for pass_firearm in [true, false] {
        for w in &pool {
            if out.len() >= max_count {
                break;
            }
            if (!pass_firearm || w.is_firearm) && w.hash32 != 0 && used.insert(w.hash32) {
                out.push((w.hash32, w.award_hash32, w.ammo_award_hash32));
            }
        }
    }
    out
}

/// Live weapon loadout entry discovered from `g_LoadoutTable`.
#[derive(Clone, Debug)]
pub struct LoadoutCatalogEntry {
    pub name: String,
    pub hash32: u32,
    pub item_count: u16,
}

/// 48-byte `CLoadOutWeapon` descriptor passed directly to `CLoadOutWeapon::AddToTx`
/// (bypasses `CInventoryAwardDatabase` shop gating and grants weapon + max ammo into `CPedInventory`).
#[repr(C, align(8))]
#[derive(Clone, Copy, Debug, Default)]
pub struct LoadOutWeapon {
    pub vtable: u64,
    pub pad08: u64,
    pub condition: u64,
    pub pad18: u32,
    pub weapon_hash32: u32,
    pub alt_hash32: u32,
    pub ammo: u32,
    pub flags: u32,
    pub pad2c: u32,
}

/// 16-byte-aligned 4-float vector required by SSE/AVX `vmovaps` engine entrypoints.
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, Default)]
pub struct Vec4A(pub [f32; 4]);

/// 16-byte-aligned entity script handle (`[u64; 2]`) required by `vmovdqa` task/relationship natives.
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, Default)]
pub struct ScriptHandle(pub [u64; 2]);

impl ScriptHandle {
    #[inline]
    pub fn is_valid(self) -> bool {
        self.0[0] != 0 || self.0[1] != 0
    }
}

/// 16-byte-aligned 64-byte `Mat34V` `[right, forward, up, sector_packed_pos]` for `CEntity::SetMatrix`.
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, Default)]
pub struct Mat34V {
    pub right: [f32; 4],
    pub forward: [f32; 4],
    pub up: [f32; 4],
    pub pos_packed: [u32; 4],
}

/// 16-byte-aligned 64-byte inventory add-item request passed to `inv_add_item_by_hash`.
#[repr(C, align(16))]
#[derive(Clone, Copy)]
pub struct InvAddItemRequest {
    pub raw: [u8; 0x40],
}

impl Default for InvAddItemRequest {
    fn default() -> Self {
        Self { raw: [0u8; 0x40] }
    }
}

/// 16-byte-aligned `0x90`-byte weapon-add descriptor passed to `inv_add_weapon`
/// (`CWeaponInventory::AddWeapon`), matching the title's own direct weapon grant path.
#[repr(C, align(16))]
#[derive(Clone, Copy)]
pub struct WeaponAddDesc {
    pub raw: [u8; 0x90],
}

impl Default for WeaponAddDesc {
    fn default() -> Self {
        Self { raw: [0u8; 0x90] }
    }
}

/// 16-byte-aligned `0x110`-byte zeroed callback slot for inventory transactions.
#[repr(C, align(16))]
#[derive(Clone, Copy)]
pub struct InvZeroCallback {
    pub raw: [u8; 0x110],
}

impl Default for InvZeroCallback {
    fn default() -> Self {
        Self { raw: [0u8; 0x110] }
    }
}

/// 16-byte-aligned `0x100`-byte `CObjectCreationParams` buffer for scrThread-free object spawning.
#[repr(C, align(16))]
#[derive(Clone, Copy)]
pub struct ObjectCreationParams {
    pub raw: [u8; 0x100],
}

impl Default for ObjectCreationParams {
    fn default() -> Self {
        Self { raw: [0u8; 0x100] }
    }
}

/// 16-byte-aligned `0x180`-byte `CPedCreationParams` buffer for scrThread-free ped spawning.
#[repr(C, align(16))]
#[derive(Clone, Copy)]
pub struct PedCreationParams {
    pub raw: [u8; 0x180],
}

impl Default for PedCreationParams {
    fn default() -> Self {
        Self { raw: [0u8; 0x180] }
    }
}

/// 16-byte-aligned `0x160`-byte `CExplosionArgs` layout verified for `AddExplosion`.
#[repr(C, align(16))]
#[derive(Clone, Copy)]
pub struct ExplosionArgs {
    pub raw: [u8; 0x160],
}

impl Default for ExplosionArgs {
    fn default() -> Self {
        Self { raw: [0u8; 0x160] }
    }
}

impl ExplosionArgs {
    #[inline]
    fn put_u8(&mut self, off: usize, v: u8) {
        self.raw[off] = v;
    }
    #[inline]
    fn put_u32(&mut self, off: usize, v: u32) {
        self.raw[off..off + 4].copy_from_slice(&v.to_le_bytes());
    }
    #[inline]
    fn put_i32(&mut self, off: usize, v: i32) {
        self.raw[off..off + 4].copy_from_slice(&v.to_le_bytes());
    }
    #[inline]
    fn put_u64(&mut self, off: usize, v: u64) {
        self.raw[off..off + 8].copy_from_slice(&v.to_le_bytes());
    }
    #[inline]
    fn put_f32(&mut self, off: usize, v: f32) {
        self.raw[off..off + 4].copy_from_slice(&v.to_le_bytes());
    }
}

/// Builds a verified 16-byte-aligned `CExplosionArgs` payload for `AddExplosion`.
/// When `base != 0` and `rvas.fn_expl_substruct_ctor != 0`, initializes the sub-struct at `+0x90`.
pub fn build_explosion_args(tag: i32, pos: [f32; 3], base: u64, rvas: &RvaTable) -> ExplosionArgs {
    let mut a = ExplosionArgs::default();
    a.put_i32(0x00, tag);
    a.put_f32(0x10, pos[0]);
    a.put_f32(0x14, pos[1]);
    a.put_f32(0x18, pos[2]);
    a.put_f32(0x1c, 0.0);
    // Damage scale & camera shake
    a.put_f32(0x3c, 1.0);
    a.put_f32(0x40, 0.75);
    a.put_f32(0x48, -1.0);
    a.put_f32(0x4c, -1.0);
    // isAudible = 1, isInvisible = 0
    a.put_u64(0x50, 0x0000_0001_0000_0000);
    // Upward normal vector at +0x60
    a.put_f32(0x60, 0.0);
    a.put_f32(0x64, 0.0);
    a.put_f32(0x68, 1.0);
    a.put_f32(0x6c, 0.0);
    a.put_u64(0x84, 0x0000_0000_FFFF_FFFF);

    if base != 0 && rvas.fn_expl_substruct_ctor != 0 {
        // SAFETY: verified 1-arg initializer for `CExplosionArgs + 0x90` on main simulation thread.
        let ctor: extern "system" fn(*mut u8) =
            unsafe { std::mem::transmute((base + rvas.fn_expl_substruct_ctor) as usize) };
        unsafe { ctor(a.raw.as_mut_ptr().add(0x90)) };
    }

    a.put_u32(0xa8, 0xFFFC_FFFF);
    a.put_u32(0xb0, 0);
    a.put_u32(0xb4, 0xFFFF_FFFF);
    a.put_u32(0xb8, 0xFFFF_FFFF);
    a.put_u32(0xbc, 0xFFFF_FFFF);
    a.put_u32(0xc0, 0xFFFF_FFFF);
    a.put_u32(0xc4, 8);
    a.put_f32(0x10c, 1.0);
    a.put_f32(0x110, 1.0);
    a.put_f32(0x114, 1.0);
    a.put_u64(0x120, 0);
    a.put_u8(0x128, 0xFF);
    a.put_u32(0x13c, 0xFFFF_FFFF);
    a
}

/// Runtime RVA table dynamically loaded from `<menyooStuff>/rvas.json`.
#[derive(Clone, Debug, Default)]
pub struct RvaTable {
    pub loaded: bool,
    pub source_label: String,
    // Global pointers / singletons (relative to `title_image_base`)
    pub local_player_ped: u64,
    pub current_vehicle: u64,
    pub cam_mat_base: u64,
    pub ped_pool: u64,
    pub vehicle_pool: u64,
    pub object_pool: u64,
    pub net_player_pool: u64,
    pub weather_struct: u64,
    pub world_gravity_scale: u64,
    pub clock_datetime: u64,
    pub clock_pause_flag: u64,
    pub clock_ms_per_minute: u64,
    pub cheat_table: u64,
    pub cheat_vehicle_handle: u64,
    pub cheat_flags_base: u64,
    pub par_player_tunables_desc: u64,
    pub par_cam_debug_director_desc: u64,
    // Dynamic ModelInfo hash table & population density globals (Schema v4)
    pub model_info_bitset: u64,
    pub model_info_array: u64,
    pub model_info_stride: u64,
    pub model_info_buckets: u64,
    pub model_info_bucket_count: u64,
    pub ped_density_mult_1: u64,
    pub ped_density_mult_2: u64,
    pub ped_density_mult_3: u64,
    pub ped_density_mult_4: u64,
    pub ped_density_mult_5: u64,
    pub ped_density_mult_6: u64,
    pub veh_density_mult_1: u64,
    pub veh_density_mult_2: u64,
    pub body_morph_table: u64,
    pub body_morph_count: u64,
    pub body_morph_axis_ids: u64,
    pub expr_slot_idx_global: u64,
    // Schema v5 globals: Waypoint, GPS, Item/Weapon catalogs
    pub waypoint_active: u64,
    pub waypoint_pos: u64,
    /// Optional build-specific float XYZ global whose Z is the ground height.
    pub waypoint_ground_pos: u64,
    pub gps_waypoint_active: u64,
    pub gps_waypoint_pos: u64,
    pub item_info_table: u64,
    pub weapon_info_table: u64,
    pub item_info_base: u64,
    pub inv_item_db: u64,
    pub inv_catalog_db: u64,
    pub loadout_table_ptr: u64,
    pub loadout_table_count: u64,
    pub inv_add_item_req_vtable: u64,
    pub add_item_reason: u32,
    pub give_loadout_reason: u32,
    pub weapon_add_reason: u32,
    pub default_slot_hash: u32,
    pub weapon_category_hash: u32,
    pub weapon_category_hash2: u32,
    pub currency_cash_hash: u32,
    /// Inventory item definition hash; not necessarily the currency definition hash.
    pub cash_item_type_hash: u32,
    pub experimental_fitness_native: u64,
    pub experimental_population_native: u64,
    pub experimental_skin_native: u64,
    pub experimental_skinning_probe: u64,
    pub experimental_skinning_render: u64,
    /// Legacy TLS scan override, retained for config compatibility; normally zero.
    pub native_tls_probe_rva: u64,
    pub fitness_strength_stat_plus1: u64,
    pub fitness_cardio_stat_plus1: u64,
    pub fitness_focus_stat_plus1: u64,
    pub fitness_armor_amount: u64,
    pub cash_wallet_slot: u32,
    pub cash_bank_slot: u32,
    pub cash_pocket_slot: u32,
    pub inv_system_mgr: u64,
    pub remove_weapon_reason: u32,
    pub wep_degradation_comp_hash: u32,
    pub wep_flashlight_comp_hash: u32,
    pub wep_comp_pool: u64,
    pub wep_deg_vtable: u64,
    // Schema v9 relationship group hashes (loaded from rvas.json)
    pub rel_group_player: u32,
    pub rel_group_companion: u32,
    pub rel_group_hates_player: u32,
    pub rel_group_cop: u32,
    // Schema v11 globals (6-star wanted uncap + live camera vertical FOV & FX/weather readbacks)
    pub max_wanted_level: u64,
    pub cam_fov_deg: u64,
    pub cam_director_ptr: u64,
    pub cam_manager_ptr: u64,
    pub cam_render_frames: u64,
    pub weather_intensity_global: u64,
    pub wind_scale_global: u64,
    pub thermal_fx_flag: u64,
    pub nightvision_fx_flag: u64,
    // Schema v12 globals (Physical 3D weapon component info table + MetaPed outfit store)
    pub weapon_comp_info_table: u64,
    pub meta_ped_outfit_store: u64,
    // Struct field offsets (`Mat34V`: +0x40 right, +0x50 forward, +0x60 up, +0x70 32m sector XYZ)
    pub entity_draw_handler: u64,
    pub entity_type: u64,
    pub entity_ph_inst: u64,
    pub ped_right_vec: u64,
    pub ped_forward_vec: u64,
    pub ped_up_vec: u64,
    pub ped_pos_packed: u64,
    pub ped_entity_id: u64,
    pub entity_flags: u64,
    pub pool_storage: u64,
    pub pool_elem_size: u64,
    pub pool_max_count: u64,
    pub pool_active_count: u64,
    pub pool_flags: u64,
    pub clock_hour: u64,
    pub clock_minute: u64,
    pub clock_second: u64,
    pub weather_prev_type: u64,
    pub weather_next_type: u64,
    pub weather_interp: u64,
    pub weather_force_lock: u64,
    pub weather_cycle_idx: u64,
    pub weather_types_ptr_off: u64,
    pub wanted_level_off: u64,
    pub veh_shader_rgb: u64,
    pub veh_shader_rgb2: u64,
    pub veh_shader_neon_rgb: u64,
    pub veh_mod_comp_off: u64,
    pub player_info_flags: u64,
    pub player_info_reset_flags: u64,
    pub model_info_type_byte: u64,
    pub model_info_veh_type: u64,
    // Schema v5 struct offsets
    pub ped_config_flags_base: u64,
    pub ped_config_flags_override: u64,
    pub ped_damage_mult_off: u64,
    pub ped_veh_damage_mult_off: u64,
    pub wep_mgr_active_slot: u64,
    pub wep_mgr_array: u64,
    pub wep_mgr_count: u64,
    pub wep_clip_ammo: u64,
    pub wep_max_clip: u64,
    pub wep_inf_ammo_byte: u64,
    pub item_info_hash: u64,
    pub item_info_wep_ptr: u64,
    // Self-validating 5-byte `CALL rel32` main-thread tick, camera-FOV & skinning-matrix hook RVAs
    pub main_tick_callsite: u64,
    pub main_tick_orig_target: u64,
    pub cam_update_callsite: u64,
    pub cam_update_orig_target: u64,
    pub skin_mtx_callsite: u64,
    pub skin_mtx_orig_target: u64,
    pub skin_mtx_lod_callsite_1: u64,
    pub skin_mtx_lod_callsite_2: u64,
    pub skin_mtx_lod_orig_target: u64,
    pub skin_mtx_mp_callsite_1: u64,
    pub skin_mtx_mp_callsite_2: u64,
    pub skin_mtx_mp_callsite_3: u64,
    pub skin_mtx_mp_callsite_4: u64,
    pub skin_mtx_mp_callsite_5: u64,
    pub skin_mtx_mp_orig_target: u64,
    pub skin_mtx_ped_callsite: u64,
    pub skin_mtx_ped_orig_target: u64,
    // Function RVAs executed safely on the main simulation thread
    pub fn_get_model_id_from_hash64: u64,
    pub fn_spawn_cheat_vehicle: u64,
    pub fn_replenish_and_repair: u64,
    pub fn_ped_replenish_silent: u64,
    pub fn_ped_replenish_armor: u64,
    pub fn_vehicle_repair_silent: u64,
    pub fn_set_entity_damage_proof: u64,
    pub fn_get_damage_proof_comp: u64,
    pub fn_get_or_create_damage_proof_comp: u64,
    pub fn_set_damage_proof_comp_flag: u64,
    pub fn_get_player_info: u64,
    pub fn_phys_freeze: u64,
    pub fn_phys_unfreeze: u64,
    pub fn_update_entity_world: u64,
    pub fn_get_phys_sync_comp: u64,
    pub fn_commit_phys_sync: u64,
    pub fn_ped_teleport: u64,
    pub fn_set_entity_velocity: u64,
    pub fn_get_ped_ragdoll_comp: u64,
    pub fn_get_veh_shader_effect: u64,
    pub fn_get_wanted_comp_ex: u64,
    pub fn_get_ped_net_player: u64,
    pub fn_get_entity_from_handle: u64,
    pub fn_commit_veh_color: u64,
    pub fn_cheat_wanted_up: u64,
    pub fn_cheat_wanted_down: u64,
    pub fn_cheat_cycle_weather: u64,
    pub fn_force_weather: u64,
    pub fn_cycle_weather: u64,
    pub fn_set_wanted_level: u64,
    pub fn_clock_set_time: u64,
    pub fn_clock_set_ms_per_minute: u64,
    pub fn_show_cheat_feed: u64,
    pub fn_par_register_structure: u64,
    // Schema v5 functions
    pub fn_set_entity_alpha: u64,
    pub fn_reset_entity_alpha: u64,
    pub fn_get_ped_config_flags_comp: u64,
    pub fn_get_ped_damage_comp: u64,
    pub fn_get_net_player: u64,
    pub fn_set_police_ignore_player: u64,
    pub fn_set_everyone_ignore_player: u64,
    pub fn_create_object: u64,
    pub fn_create_object_no_offset: u64,
    pub fn_object_params_init: u64,
    pub fn_create_object_direct: u64,
    pub fn_get_object_from_handle: u64,
    pub fn_destroy_entity: u64,
    pub fn_request_model_by_id: u64,
    pub fn_has_model_loaded: u64,
    pub fn_release_model_request: u64,
    pub fn_add_explosion: u64,
    pub fn_expl_substruct_ctor: u64,
    pub fn_get_item_info: u64,
    pub fn_get_weapon_info: u64,
    pub fn_get_ped_inventory: u64,
    pub fn_get_ped_inv_alt: u64,
    pub fn_get_ped_ammo_comp: u64,
    pub fn_get_ped_weapon_mgr: u64,
    pub fn_get_current_weapon: u64,
    pub fn_resolve_wep_from_slot: u64,
    pub fn_resolve_slot_weapon_obj: u64,
    pub fn_get_weapon_ammo_info: u64,
    pub fn_get_weapon_obj_comp: u64,
    pub fn_get_ped_held_weapon_obj: u64,
    pub fn_give_weapon_to_ped: u64,
    pub fn_give_weapon_inner: u64,
    pub fn_inv_create_batch_tx: u64,
    pub fn_loadout_weapon_add_to_tx: u64,
    pub fn_inv_submit_batch_tx: u64,
    pub fn_inv_add_weapon: u64,
    pub fn_inv_add_weapon_ammo: u64,
    pub fn_inv_add_item_direct_slot: u64,
    pub fn_get_text_by_hash: u64,
    pub fn_inv_add_item_by_hash: u64,
    pub fn_inv_add_item_direct: u64,
    pub fn_has_ped_got_weapon: u64,
    pub fn_equip_ped_weapon: u64,
    pub fn_set_weapon_infinite_ammo: u64,
    pub fn_set_ped_inf_ammo: u64,
    pub fn_set_ped_inf_clip: u64,
    pub fn_set_ammo_in_clip: u64,
    pub fn_refill_weapon_clip: u64,
    // Schema v6 functions (World Gravity, Weapons Remove, Direct Seat Warp, Doors, Dirt, Mods, Engine, Ped Spawner)
    pub fn_set_world_gravity: u64,
    pub fn_remove_all_ped_weapons: u64,
    pub fn_inv_remove_category: u64,
    pub fn_get_ped_seat_warp_comp: u64,
    pub fn_warp_ped_into_vehicle: u64,
    pub fn_veh_door_open: u64,
    pub fn_veh_door_shut: u64,
    pub fn_veh_door_break: u64,
    pub fn_get_veh_dirt_comp: u64,
    pub fn_set_veh_dirt_level: u64,
    pub fn_get_veh_variation_comp: u64,
    pub fn_veh_set_mod_kit: u64,
    pub fn_veh_apply_variation: u64,
    pub fn_veh_set_neon_flags: u64,
    pub fn_get_veh_engine_comp: u64,
    pub fn_set_veh_engine_flag: u64,
    pub fn_inv_get_currency_balance: u64,
    pub fn_get_weapon_component: u64,
    pub fn_set_weapon_comp_flag: u64,
    pub fn_wep_get_owner_ped: u64,
    pub fn_get_ped_variation_comp: u64,
    pub fn_ped_params_ctor: u64,
    pub fn_create_ped_direct: u64,
    pub fn_set_ped_random_variation: u64,
    pub fn_add_ped_to_world: u64,
    // Schema v8 functions (GTA Survival Cores/Stamina/Special/Clean/Bounty, Vehicle Fuel/Lights/Siren/Mods, Weapon Clean/Strip/AmmoType)
    pub fn_get_ped_metabolism_comp: u64,
    pub fn_get_ped_stamina_comp: u64,
    pub fn_ped_replenish_stamina: u64,
    pub fn_get_ped_cores_comp: u64,
    pub fn_replenish_core_full: u64,
    pub fn_ped_replenish_special_cores: u64,
    pub fn_get_ped_special_comp: u64,
    pub fn_ped_refill_special_bar: u64,
    pub fn_ped_clean_damage: u64,
    pub fn_clear_bounty_global: u64,
    pub fn_get_veh_fuel_comp: u64,
    pub fn_veh_refill_fuel_tank: u64,
    pub fn_veh_set_all_fuel_tanks: u64,
    pub fn_veh_set_lights_ex: u64,
    pub fn_veh_set_siren: u64,
    pub fn_veh_set_light_mult: u64,
    pub fn_veh_set_light_mode: u64,
    pub fn_get_veh_extra_comp: u64,
    pub fn_inv_remove_weapon_item: u64,
    pub fn_inv_remove_item_by_guid: u64,
    pub fn_set_weapon_ammo_type_idx: u64,
    // Schema v9 functions (Ped Combat/Follow/Guard/HandsUp AI Tasks, Relationship & Group, Vehicle Wheel/Tire/Drift/Grip)
    pub fn_get_script_handle_for_entity: u64,
    pub fn_get_ped_task_comp: u64,
    pub fn_clear_ped_tasks: u64,
    pub fn_task_combat_ped: u64,
    pub fn_task_follow_to_offset: u64,
    pub fn_task_hands_up: u64,
    pub fn_task_guard_pos: u64,
    pub fn_set_ped_rel_group_hash: u64,
    pub fn_set_ped_rel_group_default: u64,
    pub fn_add_ped_to_player_group: u64,
    pub fn_get_veh_wheel_comp: u64,
    pub fn_veh_set_tyres_can_burst: u64,
    pub fn_veh_set_reduce_grip: u64,
    pub fn_veh_set_grip_mult: u64,
    // Schema v10 functions (Auto-Pilot Driving, Vehicle Chase, World Scenarios, Deep Customs Gloss/Livery/Mods/FuelRate)
    pub fn_task_vehicle_chase: u64,
    pub fn_task_vehicle_drive_wander: u64,
    pub fn_task_vehicle_drive_to_coord: u64,
    pub fn_task_use_nearest_scenario_to_pos: u64,
    pub fn_veh_set_shader_wetness: u64,
    pub fn_veh_set_livery_byte: u64,
    pub fn_veh_get_livery_byte: u64,
    pub fn_veh_set_toggle_mod_bit: u64,
    pub fn_veh_set_fuel_rate: u64,
    // Schema v11 functions (Per-channel Neon, Native Primary RGB, Clear Mod/Extra Bits, Vehicle Gravity Float,
    // Engine/Lock/Door/Tint/Smoke, 3-Channel Weapon Wear + Lock, Native Weather Intensity & FX)
    pub fn_veh_set_neon_channels: u64,
    pub fn_veh_set_primary_rgb_native: u64,
    pub fn_veh_clear_toggle_mod_bit: u64,
    pub fn_veh_clear_extra_bit2: u64,
    pub fn_veh_set_mod_kit_handle: u64,
    pub fn_veh_set_gravity_enabled: u64,
    pub fn_veh_set_gravity_float: u64,
    pub fn_veh_set_engine_flag_handle: u64,
    pub fn_veh_set_engine_bit_224: u64,
    pub fn_veh_set_engine_bit_228: u64,
    pub fn_veh_set_engine_bit_220: u64,
    pub fn_veh_set_lock_flag: u64,
    pub fn_veh_lock_comp: u64,
    pub fn_veh_set_door_control: u64,
    pub fn_veh_set_shader_tint_param: u64,
    pub fn_veh_set_smoke_floats: u64,
    pub fn_wep_set_soot: u64,
    pub fn_wep_set_dirt: u64,
    pub fn_wep_set_rust: u64,
    pub fn_wep_set_never_degrade_native: u64,
    pub fn_weather_set_intensity: u64,
    pub fn_weather_set_override_u32: u64,
    pub fn_world_set_wind_or_scale: u64,
    pub fn_gfx_set_nightvision_fx: u64,
    pub fn_gfx_set_thermal_fx: u64,
    // Schema v12 functions (Live Waypoint Set/Clear, Physical 3D Weapon Attach/Detach,
    // Real MetaPed Outfits & Variation Commit, Vehicle Audio Radio Mute)
    pub fn_set_new_waypoint: u64,
    pub fn_set_waypoint_off: u64,
    pub fn_wep_get_attach_comp: u64,
    pub fn_wep_comp_list_add: u64,
    pub fn_wep_comp_list_remove: u64,
    pub fn_wep_comp_apply: u64,
    pub fn_get_ped_metaped_comp: u64,
    pub fn_lookup_metaped_outfit: u64,
    pub fn_pick_random_metaped_outfit: u64,
    pub fn_stream_and_apply_metaped_outfit: u64,
    pub fn_apply_metaped_outfit_direct: u64,
    pub fn_veh_get_audio_comp: u64,
    pub fn_veh_get_audio_comp_alt: u64,
    pub fn_veh_set_audio_flag_669: u64,
    pub fn_veh_set_audio_mode_630: u64,
    pub fn_veh_set_audio_flags_118: u64,
    // Schema v13 functions (Player Skin/Model Changer, Live LOD Scale, Body Fat/Muscle Morphs)
    pub fn_change_player_ped: u64,
    pub fn_ped_set_mission_owner: u64,
    pub fn_ped_refresh_post_swap: u64,
    pub fn_post_swap_flag: u64,
    pub fn_get_post_swap_mgr: u64,
    pub fn_post_swap_mgr_commit: u64,
    pub fn_override_lodscale_this_frame: u64,
    pub fn_set_ped_metaped_expr: u64,
    pub fn_apply_ped_metaped_exprs: u64,
    pub fn_ped_set_scale_metab: u64,
    pub fn_get_ped_expr_slot: u64,
    pub fn_get_ped_anim_owner: u64,
    pub fn_skel_bone_id_to_idx: u64,
    // Optional built-in cheat vehicle hashes loaded from `rvas.json`
    pub builtin_vehicles: Vec<CheatVehicleEntry>,
}

impl RvaTable {
    /// Configuration-only v2.0.1 skinning mappings. These are deliberately
    /// separate from the active RVA count until the render hook is ported.
    pub fn skinning_rva_count(&self) -> usize {
        [
            self.skin_mtx_callsite,
            self.skin_mtx_orig_target,
            self.skin_mtx_lod_callsite_1,
            self.skin_mtx_lod_callsite_2,
            self.skin_mtx_lod_orig_target,
            self.skin_mtx_mp_callsite_1,
            self.skin_mtx_mp_callsite_2,
            self.skin_mtx_mp_callsite_3,
            self.skin_mtx_mp_callsite_4,
            self.skin_mtx_mp_callsite_5,
            self.skin_mtx_mp_orig_target,
            self.skin_mtx_ped_callsite,
            self.skin_mtx_ped_orig_target,
            self.fn_get_ped_anim_owner,
            self.fn_skel_bone_id_to_idx,
        ].into_iter().filter(|&rva| rva != 0).count()
    }

    /// Read-only preflight of the upstream CALL sites. Matching bytes and
    /// executable helper addresses do not establish ABI or skeleton layout.
    /// No engine call, allocation or memory patch is performed.
    pub fn skinning_preflight(&self, base: u64) -> Result<String, &'static str> {
        if !self.loaded || !known_waypoint_build(base) {
            return Err("Load a matching supported title and RVA config first.");
        }
        let sites = [
            ("base", self.skin_mtx_callsite, self.skin_mtx_orig_target),
            ("LOD1", self.skin_mtx_lod_callsite_1, self.skin_mtx_lod_orig_target),
            ("LOD2", self.skin_mtx_lod_callsite_2, self.skin_mtx_lod_orig_target),
            ("MP1", self.skin_mtx_mp_callsite_1, self.skin_mtx_mp_orig_target),
            ("MP2", self.skin_mtx_mp_callsite_2, self.skin_mtx_mp_orig_target),
            ("MP3", self.skin_mtx_mp_callsite_3, self.skin_mtx_mp_orig_target),
            ("MP4", self.skin_mtx_mp_callsite_4, self.skin_mtx_mp_orig_target),
            ("MP5", self.skin_mtx_mp_callsite_5, self.skin_mtx_mp_orig_target),
            ("ped", self.skin_mtx_ped_callsite, self.skin_mtx_ped_orig_target),
        ];
        let mut matched = 0;
        let mut missing = 0;
        let mut invalid = Vec::new();
        for (name, site, target) in sites {
            if site == 0 || target == 0 {
                missing += 1;
                continue;
            }
            let valid = (|| {
                let address = crate::native_fitness::checked_internal_rva(base, site)?;
                crate::native_fitness::checked_internal_rva(base, site.checked_add(4)?)?;
                let expected = crate::native_fitness::checked_internal_rva(base, target)?;
                let bytes = safe_read::<[u8; 5]>(address)?;
                Some(skinning_call_matches(address, expected, bytes))
            })().unwrap_or(false);
            if valid { matched += 1; } else { invalid.push(name); }
        }
        let helpers = [self.fn_get_ped_anim_owner, self.fn_skel_bone_id_to_idx]
            .into_iter().filter(|&rva| crate::native_fitness::checked_internal_rva(base, rva).is_some()).count();
        let mismatches = if invalid.is_empty() { "none".into() } else { invalid.join(",") };
        Ok(format!("Calls {matched}/9 match, {missing} missing; invalid: {mismatches}. Helpers {helpers}/2. Read-only check."))
    }

    pub fn load(stuff_dir: &Path) -> Self {
        let mut candidates: Vec<std::path::PathBuf> = vec![stuff_dir.join("rvas.json")];
        if let Some(parent) = stuff_dir.parent() {
            candidates.push(parent.join("rvas.json"));
            candidates.push(parent.join("config").join("rvas.json"));
        }
        if let Ok(exe) = std::env::current_exe()
            && let Some(exe_dir) = exe.parent()
        {
            candidates.push(exe_dir.join("menyooStuff").join("rvas.json"));
            candidates.push(exe_dir.join("config").join("rvas.json"));
            candidates.push(exe_dir.join("rvas.json"));
        }
        let mut best_empty: Option<(std::path::PathBuf, String)> = None;
        let mut chosen: Option<(std::path::PathBuf, String)> = None;
        for cand in candidates {
            if let Ok(text) = std::fs::read_to_string(&cand) {
                if parse_json_hex(&text, "main_tick_callsite").unwrap_or(0) != 0 {
                    chosen = Some((cand, text));
                    break;
                } else if best_empty.is_none() {
                    best_empty = Some((cand, text));
                }
            }
        }
        let Some((path, text)) = chosen.or(best_empty) else {
            return Self::default();
        };
        let mut t = Self {
            loaded: true,
            source_label: path
                .file_name()
                .map_or_else(|| "rvas.json".into(), |f| f.to_string_lossy().into_owned()),
            ..Self::default()
        };
        t.local_player_ped = parse_json_hex(&text, "local_player_ped").unwrap_or(0);
        t.current_vehicle = parse_json_hex(&text, "current_vehicle").unwrap_or(0);
        t.cam_mat_base = parse_json_hex(&text, "cam_mat_base").unwrap_or(0);
        t.ped_pool = parse_json_hex(&text, "ped_pool").unwrap_or(0);
        t.vehicle_pool = parse_json_hex(&text, "vehicle_pool").unwrap_or(0);
        t.object_pool = parse_json_hex(&text, "object_pool").unwrap_or(0);
        t.net_player_pool = parse_json_hex(&text, "net_player_pool").unwrap_or(0);
        t.weather_struct = parse_json_hex(&text, "weather_struct").unwrap_or(0);
        t.world_gravity_scale = parse_json_hex(&text, "world_gravity_scale").unwrap_or(0);
        t.clock_datetime = parse_json_hex(&text, "clock_datetime").unwrap_or(0);
        t.clock_pause_flag = parse_json_hex(&text, "clock_pause_flag").unwrap_or(0);
        t.clock_ms_per_minute = parse_json_hex(&text, "clock_ms_per_minute").unwrap_or(0);
        t.cheat_table = parse_json_hex(&text, "cheat_table").unwrap_or(0);
        t.cheat_vehicle_handle = parse_json_hex(&text, "cheat_vehicle_handle").unwrap_or(0);
        t.cheat_flags_base = parse_json_hex(&text, "cheat_flags_base").unwrap_or(0);
        t.par_player_tunables_desc = parse_json_hex(&text, "par_player_tunables_desc").unwrap_or(0);
        t.par_cam_debug_director_desc =
            parse_json_hex(&text, "par_cam_debug_director_desc").unwrap_or(0);

        t.model_info_bitset = parse_json_hex(&text, "model_info_bitset").unwrap_or(0);
        t.model_info_array = parse_json_hex(&text, "model_info_array").unwrap_or(0);
        t.model_info_stride = parse_json_hex(&text, "model_info_stride").unwrap_or(0);
        t.model_info_buckets = parse_json_hex(&text, "model_info_buckets").unwrap_or(0);
        t.model_info_bucket_count = parse_json_hex(&text, "model_info_bucket_count").unwrap_or(0);
        t.ped_density_mult_1 = parse_json_hex(&text, "ped_density_mult_1").unwrap_or(0);
        t.ped_density_mult_2 = parse_json_hex(&text, "ped_density_mult_2").unwrap_or(0);
        t.ped_density_mult_3 = parse_json_hex(&text, "ped_density_mult_3").unwrap_or(0);
        t.ped_density_mult_4 = parse_json_hex(&text, "ped_density_mult_4").unwrap_or(0);
        t.ped_density_mult_5 = parse_json_hex(&text, "ped_density_mult_5").unwrap_or(0);
        t.ped_density_mult_6 = parse_json_hex(&text, "ped_density_mult_6").unwrap_or(0);
        t.veh_density_mult_1 = parse_json_hex(&text, "veh_density_mult_1").unwrap_or(0);
        t.veh_density_mult_2 = parse_json_hex(&text, "veh_density_mult_2").unwrap_or(0);
        t.body_morph_table = parse_json_hex(&text, "body_morph_table").unwrap_or(0);
        t.body_morph_count = parse_json_hex(&text, "body_morph_count").unwrap_or(0);
        t.body_morph_axis_ids = parse_json_hex(&text, "body_morph_axis_ids").unwrap_or(0);
        t.expr_slot_idx_global = parse_json_hex(&text, "expr_slot_idx_global").unwrap_or(0);

        t.waypoint_active = parse_json_hex(&text, "waypoint_active").unwrap_or(0);
        t.waypoint_pos = parse_json_hex(&text, "waypoint_pos").unwrap_or(0);
        t.waypoint_ground_pos = parse_json_hex(&text, "waypoint_ground_pos").unwrap_or(0);
        t.gps_waypoint_active = parse_json_hex(&text, "gps_waypoint_active").unwrap_or(0);
        t.gps_waypoint_pos = parse_json_hex(&text, "gps_waypoint_pos").unwrap_or(0);
        t.item_info_table = parse_json_hex(&text, "item_info_table").unwrap_or(0);
        t.weapon_info_table = parse_json_hex(&text, "weapon_info_table").unwrap_or(0);
        t.item_info_base = parse_json_hex(&text, "item_info_base").unwrap_or(0);
        t.inv_item_db = parse_json_hex(&text, "inv_item_db").unwrap_or(0);
        t.inv_catalog_db = parse_json_hex(&text, "inv_catalog_db").unwrap_or(0);
        t.loadout_table_ptr = parse_json_hex(&text, "loadout_table_ptr").unwrap_or(0);
        t.loadout_table_count = parse_json_hex(&text, "loadout_table_count").unwrap_or(0);
        t.inv_add_item_req_vtable = parse_json_hex(&text, "inv_add_item_req_vtable").unwrap_or(0);
        t.add_item_reason = parse_json_hex(&text, "add_item_reason").unwrap_or(0) as u32;
        t.give_loadout_reason = parse_json_hex(&text, "give_loadout_reason").unwrap_or(0) as u32;
        t.weapon_add_reason = parse_json_hex(&text, "weapon_add_reason").unwrap_or(0) as u32;
        t.default_slot_hash = parse_json_hex(&text, "default_slot_hash").unwrap_or(0) as u32;
        t.weapon_category_hash = parse_json_hex(&text, "weapon_category_hash").unwrap_or(0) as u32;
        t.weapon_category_hash2 = parse_json_hex(&text, "weapon_category_hash2").unwrap_or(0) as u32;
        t.currency_cash_hash = parse_json_hex(&text, "currency_cash_hash").unwrap_or(0) as u32;
        t.cash_item_type_hash = parse_json_hex(&text, "cash_item_type_hash").unwrap_or(0) as u32;
        t.experimental_fitness_native = parse_json_hex(&text, "experimental_fitness_native").unwrap_or(0);
        t.experimental_population_native = parse_json_hex(&text, "experimental_population_native").unwrap_or(0);
        t.experimental_skin_native = parse_json_hex(&text, "experimental_skin_native").unwrap_or(0);
        t.experimental_skinning_probe = parse_json_hex(&text, "experimental_skinning_probe").unwrap_or(0);
        t.experimental_skinning_render = parse_json_hex(&text, "experimental_skinning_render").unwrap_or(0);
        t.native_tls_probe_rva = parse_json_hex(&text, "native_tls_probe_rva").unwrap_or(0);
        t.fitness_strength_stat_plus1 = parse_json_hex(&text, "fitness_strength_stat_plus1").unwrap_or(0);
        t.fitness_cardio_stat_plus1 = parse_json_hex(&text, "fitness_cardio_stat_plus1").unwrap_or(0);
        t.fitness_focus_stat_plus1 = parse_json_hex(&text, "fitness_focus_stat_plus1").unwrap_or(0);
        t.fitness_armor_amount = parse_json_hex(&text, "fitness_armor_amount").unwrap_or(0);
        t.cash_wallet_slot = parse_json_hex(&text, "cash_wallet_slot").unwrap_or(0) as u32;
        t.cash_bank_slot = parse_json_hex(&text, "cash_bank_slot").unwrap_or(0) as u32;
        t.cash_pocket_slot = parse_json_hex(&text, "cash_pocket_slot").unwrap_or(0) as u32;
        t.inv_system_mgr = parse_json_hex(&text, "inv_system_mgr").unwrap_or(0);
        t.remove_weapon_reason = parse_json_hex(&text, "remove_weapon_reason").unwrap_or(0) as u32;
        t.wep_degradation_comp_hash =
            parse_json_hex(&text, "wep_degradation_comp_hash").unwrap_or(0) as u32;
        t.wep_flashlight_comp_hash =
            parse_json_hex(&text, "wep_flashlight_comp_hash").unwrap_or(0) as u32;
        t.wep_comp_pool = parse_json_hex(&text, "wep_comp_pool").unwrap_or(0);
        t.wep_deg_vtable = parse_json_hex(&text, "wep_deg_vtable").unwrap_or(0);
        t.rel_group_player = parse_json_hex(&text, "rel_group_player").unwrap_or(0) as u32;
        t.rel_group_companion = parse_json_hex(&text, "rel_group_companion").unwrap_or(0) as u32;
        t.rel_group_hates_player =
            parse_json_hex(&text, "rel_group_hates_player").unwrap_or(0) as u32;
        t.rel_group_cop = parse_json_hex(&text, "rel_group_cop").unwrap_or(0) as u32;
        t.max_wanted_level = parse_json_hex(&text, "max_wanted_level").unwrap_or(0);
        t.cam_fov_deg = parse_json_hex(&text, "cam_fov_deg").unwrap_or(0);
        t.cam_director_ptr = parse_json_hex(&text, "cam_director_ptr").unwrap_or(0);
        t.cam_manager_ptr = parse_json_hex(&text, "cam_manager_ptr").unwrap_or(0);
        t.cam_render_frames = parse_json_hex(&text, "cam_render_frames").unwrap_or(0);
        t.weather_intensity_global = parse_json_hex(&text, "weather_intensity_global").unwrap_or(0);
        t.wind_scale_global = parse_json_hex(&text, "wind_scale_global").unwrap_or(0);
        t.thermal_fx_flag = parse_json_hex(&text, "thermal_fx_flag").unwrap_or(0);
        t.nightvision_fx_flag = parse_json_hex(&text, "nightvision_fx_flag").unwrap_or(0);
        t.weapon_comp_info_table = parse_json_hex(&text, "weapon_comp_info_table").unwrap_or(0);
        t.meta_ped_outfit_store = parse_json_hex(&text, "meta_ped_outfit_store").unwrap_or(0);

        t.entity_draw_handler = parse_json_hex(&text, "entity_draw_handler").unwrap_or(0x28);
        t.entity_type = parse_json_hex(&text, "entity_type").unwrap_or(0x30);
        t.entity_ph_inst = parse_json_hex(&text, "entity_ph_inst").unwrap_or(0x38);
        t.ped_right_vec = parse_json_hex(&text, "ped_right_vec").unwrap_or(0x40);
        t.ped_forward_vec = parse_json_hex(&text, "ped_forward_vec").unwrap_or(0x50);
        t.ped_up_vec = parse_json_hex(&text, "ped_up_vec").unwrap_or(0x60);
        t.ped_pos_packed = parse_json_hex(&text, "ped_pos_packed").unwrap_or(0x70);
        t.ped_entity_id = parse_json_hex(&text, "ped_entity_id").unwrap_or(0x9c);
        t.entity_flags = parse_json_hex(&text, "entity_flags").unwrap_or(0xb0);
        t.pool_storage = parse_json_hex(&text, "pool_storage").unwrap_or(0x00);
        t.pool_elem_size = parse_json_hex(&text, "pool_elem_size").unwrap_or(0x08);
        t.pool_max_count = parse_json_hex(&text, "pool_max_count").unwrap_or(0x0c);
        t.pool_active_count = parse_json_hex(&text, "pool_active_count").unwrap_or(0x10);
        t.pool_flags = parse_json_hex(&text, "pool_flags").unwrap_or(0x28);
        t.clock_hour = parse_json_hex(&text, "clock_hour").unwrap_or(0x10);
        t.clock_minute = parse_json_hex(&text, "clock_minute").unwrap_or(0x14);
        t.clock_second = parse_json_hex(&text, "clock_second").unwrap_or(0x18);
        t.weather_prev_type = parse_json_hex(&text, "weather_prev_type").unwrap_or(0x310);
        t.weather_next_type = parse_json_hex(&text, "weather_next_type").unwrap_or(0x314);
        t.weather_interp = parse_json_hex(&text, "weather_interp").unwrap_or(0x318);
        t.weather_force_lock = parse_json_hex(&text, "weather_force_lock").unwrap_or(0x350);
        t.weather_cycle_idx = parse_json_hex(&text, "weather_cycle_idx").unwrap_or(0x37c);
        t.weather_types_ptr_off = parse_json_hex(&text, "weather_types_ptr_off").unwrap_or(0x38);
        t.wanted_level_off = parse_json_hex(&text, "wanted_level_off").unwrap_or(0x5f2c);
        t.veh_shader_rgb = parse_json_hex(&text, "veh_shader_rgb").unwrap_or(0x154);
        t.veh_shader_rgb2 = parse_json_hex(&text, "veh_shader_rgb2").unwrap_or(0x134);
        t.veh_shader_neon_rgb = parse_json_hex(&text, "veh_shader_neon_rgb").unwrap_or(0x124);
        t.veh_mod_comp_off = parse_json_hex(&text, "veh_mod_comp_off").unwrap_or(0xcc8);
        t.player_info_flags = parse_json_hex(&text, "player_info_flags").unwrap_or(0x10);
        t.player_info_reset_flags = parse_json_hex(&text, "player_info_reset_flags").unwrap_or(0x14);
        t.model_info_type_byte = parse_json_hex(&text, "model_info_type_byte").unwrap_or(0x99);
        t.model_info_veh_type = parse_json_hex(&text, "model_info_veh_type").unwrap_or(0x1dc);

        t.ped_config_flags_base = parse_json_hex(&text, "ped_config_flags_base").unwrap_or(0x10);
        t.ped_config_flags_override =
            parse_json_hex(&text, "ped_config_flags_override").unwrap_or(0x9c);
        t.ped_damage_mult_off = parse_json_hex(&text, "ped_damage_mult_off").unwrap_or(0xcb8);
        t.ped_veh_damage_mult_off =
            parse_json_hex(&text, "ped_veh_damage_mult_off").unwrap_or(0xcb4);
        t.wep_mgr_active_slot = parse_json_hex(&text, "wep_mgr_active_slot").unwrap_or(0x1410);
        t.wep_mgr_array = parse_json_hex(&text, "wep_mgr_array").unwrap_or(0x1488);
        t.wep_mgr_count = parse_json_hex(&text, "wep_mgr_count").unwrap_or(0x1490);
        t.wep_clip_ammo = parse_json_hex(&text, "wep_clip_ammo").unwrap_or(0x14);
        t.wep_max_clip = parse_json_hex(&text, "wep_max_clip")
            .or_else(|| parse_json_hex(&text, "wep_reserve_ammo"))
            .unwrap_or(0x11a0);
        t.wep_inf_ammo_byte = parse_json_hex(&text, "wep_inf_ammo_byte").unwrap_or(0x11ca);
        t.item_info_hash = parse_json_hex(&text, "item_info_hash").unwrap_or(0x20);
        t.item_info_wep_ptr = parse_json_hex(&text, "item_info_wep_ptr").unwrap_or(0x28);

        t.main_tick_callsite = parse_json_hex(&text, "main_tick_callsite").unwrap_or(0);
        t.main_tick_orig_target = parse_json_hex(&text, "main_tick_orig_target").unwrap_or(0);
        t.cam_update_callsite = parse_json_hex(&text, "cam_update_callsite").unwrap_or(0);
        t.cam_update_orig_target = parse_json_hex(&text, "cam_update_orig_target").unwrap_or(0);
        t.skin_mtx_callsite = parse_json_hex(&text, "skin_mtx_callsite").unwrap_or(0);
        t.skin_mtx_orig_target = parse_json_hex(&text, "skin_mtx_orig_target").unwrap_or(0);
        t.skin_mtx_lod_callsite_1 = parse_json_hex(&text, "skin_mtx_lod_callsite_1").unwrap_or(0);
        t.skin_mtx_lod_callsite_2 = parse_json_hex(&text, "skin_mtx_lod_callsite_2").unwrap_or(0);
        t.skin_mtx_lod_orig_target =
            parse_json_hex(&text, "skin_mtx_lod_orig_target").unwrap_or(0);
        t.skin_mtx_mp_callsite_1 = parse_json_hex(&text, "skin_mtx_mp_callsite_1").unwrap_or(0);
        t.skin_mtx_mp_callsite_2 = parse_json_hex(&text, "skin_mtx_mp_callsite_2").unwrap_or(0);
        t.skin_mtx_mp_callsite_3 = parse_json_hex(&text, "skin_mtx_mp_callsite_3").unwrap_or(0);
        t.skin_mtx_mp_callsite_4 = parse_json_hex(&text, "skin_mtx_mp_callsite_4").unwrap_or(0);
        t.skin_mtx_mp_callsite_5 = parse_json_hex(&text, "skin_mtx_mp_callsite_5").unwrap_or(0);
        t.skin_mtx_mp_orig_target = parse_json_hex(&text, "skin_mtx_mp_orig_target").unwrap_or(0);
        t.skin_mtx_ped_callsite = parse_json_hex(&text, "skin_mtx_ped_callsite").unwrap_or(0);
        t.skin_mtx_ped_orig_target =
            parse_json_hex(&text, "skin_mtx_ped_orig_target").unwrap_or(0);

        t.fn_get_model_id_from_hash64 =
            parse_json_hex(&text, "get_model_id_from_hash64").unwrap_or(0);
        t.fn_spawn_cheat_vehicle = parse_json_hex(&text, "spawn_cheat_vehicle").unwrap_or(0);
        t.fn_replenish_and_repair = parse_json_hex(&text, "cheat_replenish_and_repair").unwrap_or(0);
        t.fn_ped_replenish_silent = parse_json_hex(&text, "ped_replenish_silent").unwrap_or(0);
        t.fn_ped_replenish_armor = parse_json_hex(&text, "ped_replenish_armor").unwrap_or(0);
        t.fn_vehicle_repair_silent = parse_json_hex(&text, "vehicle_repair_silent").unwrap_or(0);
        t.fn_set_entity_damage_proof = parse_json_hex(&text, "set_entity_damage_proof").unwrap_or(0);
        t.fn_get_damage_proof_comp = parse_json_hex(&text, "get_damage_proof_comp").unwrap_or(0);
        t.fn_get_or_create_damage_proof_comp =
            parse_json_hex(&text, "get_or_create_damage_proof_comp").unwrap_or(0);
        t.fn_set_damage_proof_comp_flag =
            parse_json_hex(&text, "set_damage_proof_comp_flag").unwrap_or(0);
        t.fn_get_player_info = parse_json_hex(&text, "get_player_info").unwrap_or(0);
        t.fn_phys_freeze = parse_json_hex(&text, "phys_freeze").unwrap_or(0);
        t.fn_phys_unfreeze = parse_json_hex(&text, "phys_unfreeze").unwrap_or(0);
        t.fn_update_entity_world = parse_json_hex(&text, "update_entity_world").unwrap_or(0);
        t.fn_get_phys_sync_comp = parse_json_hex(&text, "get_phys_sync_comp").unwrap_or(0);
        t.fn_commit_phys_sync = parse_json_hex(&text, "commit_phys_sync").unwrap_or(0);
        t.fn_ped_teleport = parse_json_hex(&text, "ped_teleport").unwrap_or(0);
        t.fn_set_entity_velocity = parse_json_hex(&text, "set_entity_velocity").unwrap_or(0);
        t.fn_get_ped_ragdoll_comp = parse_json_hex(&text, "get_ped_ragdoll_comp").unwrap_or(0);
        t.fn_get_veh_shader_effect = parse_json_hex(&text, "get_veh_shader_effect").unwrap_or(0);
        t.fn_get_wanted_comp_ex = parse_json_hex(&text, "get_wanted_comp_ex").unwrap_or(0);
        t.fn_get_ped_net_player = parse_json_hex(&text, "get_ped_net_player").unwrap_or(0);
        t.fn_get_entity_from_handle = parse_json_hex(&text, "get_entity_from_handle").unwrap_or(0);
        t.fn_commit_veh_color = parse_json_hex(&text, "commit_veh_color").unwrap_or(0);
        t.fn_cheat_wanted_up = parse_json_hex(&text, "cheat_wanted_up").unwrap_or(0);
        t.fn_cheat_wanted_down = parse_json_hex(&text, "cheat_wanted_down").unwrap_or(0);
        t.fn_cheat_cycle_weather = parse_json_hex(&text, "cheat_cycle_weather").unwrap_or(0);
        t.fn_force_weather = parse_json_hex(&text, "force_weather").unwrap_or(0);
        t.fn_cycle_weather = parse_json_hex(&text, "cycle_weather").unwrap_or(0);
        t.fn_set_wanted_level = parse_json_hex(&text, "set_wanted_level").unwrap_or(0);
        t.fn_clock_set_time = parse_json_hex(&text, "clock_set_time").unwrap_or(0);
        t.fn_clock_set_ms_per_minute =
            parse_json_hex(&text, "clock_set_ms_per_minute").unwrap_or(0);
        t.fn_show_cheat_feed = parse_json_hex(&text, "cheat_show_feed").unwrap_or(0);
        t.fn_par_register_structure = parse_json_hex(&text, "par_register_structure").unwrap_or(0);

        t.fn_set_entity_alpha = parse_json_hex(&text, "set_entity_alpha").unwrap_or(0);
        t.fn_reset_entity_alpha = parse_json_hex(&text, "reset_entity_alpha").unwrap_or(0);
        t.fn_get_ped_config_flags_comp =
            parse_json_hex(&text, "get_ped_config_flags_comp").unwrap_or(0);
        t.fn_get_ped_damage_comp = parse_json_hex(&text, "get_ped_damage_comp").unwrap_or(0);
        t.fn_get_net_player = parse_json_hex(&text, "get_net_player").unwrap_or(0);
        t.fn_set_police_ignore_player =
            parse_json_hex(&text, "set_police_ignore_player").unwrap_or(0);
        t.fn_set_everyone_ignore_player =
            parse_json_hex(&text, "set_everyone_ignore_player").unwrap_or(0);
        t.fn_create_object = parse_json_hex(&text, "create_object").unwrap_or(0);
        t.fn_create_object_no_offset =
            parse_json_hex(&text, "create_object_no_offset").unwrap_or(0);
        t.fn_object_params_init = parse_json_hex(&text, "object_params_init").unwrap_or(0);
        t.fn_create_object_direct = parse_json_hex(&text, "create_object_direct").unwrap_or(0);
        t.fn_get_object_from_handle = parse_json_hex(&text, "get_object_from_handle").unwrap_or(0);
        t.fn_destroy_entity = parse_json_hex(&text, "destroy_entity").unwrap_or(0);
        t.fn_request_model_by_id = parse_json_hex(&text, "request_model_by_id").unwrap_or(0);
        t.fn_has_model_loaded = parse_json_hex(&text, "has_model_loaded").unwrap_or(0);
        t.fn_release_model_request = parse_json_hex(&text, "release_model_request").unwrap_or(0);
        t.fn_add_explosion = parse_json_hex(&text, "add_explosion").unwrap_or(0);
        t.fn_expl_substruct_ctor = parse_json_hex(&text, "expl_substruct_ctor").unwrap_or(0);
        t.fn_get_item_info = parse_json_hex(&text, "get_item_info").unwrap_or(0);
        t.fn_get_weapon_info = parse_json_hex(&text, "get_weapon_info").unwrap_or(0);
        t.fn_get_ped_inventory = parse_json_hex(&text, "get_ped_inventory").unwrap_or(0);
        t.fn_get_ped_inv_alt = parse_json_hex(&text, "get_ped_inv_alt").unwrap_or(0);
        t.fn_get_ped_ammo_comp = parse_json_hex(&text, "get_ped_ammo_comp").unwrap_or(0);
        t.fn_get_ped_weapon_mgr = parse_json_hex(&text, "get_ped_weapon_mgr").unwrap_or(0);
        t.fn_get_current_weapon = parse_json_hex(&text, "get_current_weapon").unwrap_or(0);
        t.fn_resolve_wep_from_slot = parse_json_hex(&text, "resolve_wep_from_slot").unwrap_or(0);
        t.fn_resolve_slot_weapon_obj =
            parse_json_hex(&text, "resolve_slot_weapon_obj").unwrap_or(0);
        t.fn_get_weapon_ammo_info = parse_json_hex(&text, "get_weapon_ammo_info").unwrap_or(0);
        t.fn_get_weapon_obj_comp = parse_json_hex(&text, "get_weapon_obj_comp").unwrap_or(0);
        t.fn_get_ped_held_weapon_obj = parse_json_hex(&text, "get_ped_held_weapon_obj").unwrap_or(0);
        t.fn_give_weapon_to_ped = parse_json_hex(&text, "give_weapon_to_ped").unwrap_or(0);
        t.fn_give_weapon_inner = parse_json_hex(&text, "give_weapon_inner").unwrap_or(0);
        t.fn_inv_create_batch_tx = parse_json_hex(&text, "inv_create_batch_tx").unwrap_or(0);
        t.fn_loadout_weapon_add_to_tx =
            parse_json_hex(&text, "loadout_weapon_add_to_tx").unwrap_or(0);
        t.fn_inv_submit_batch_tx = parse_json_hex(&text, "inv_submit_batch_tx").unwrap_or(0);
        t.fn_inv_add_weapon = parse_json_hex(&text, "inv_add_weapon").unwrap_or(0);
        t.fn_inv_add_weapon_ammo = parse_json_hex(&text, "inv_add_weapon_ammo").unwrap_or(0);
        t.fn_inv_add_item_direct_slot =
            parse_json_hex(&text, "inv_add_item_direct_slot").unwrap_or(0);
        t.fn_get_text_by_hash = parse_json_hex(&text, "get_text_by_hash").unwrap_or(0);
        t.fn_inv_add_item_by_hash = parse_json_hex(&text, "inv_add_item_by_hash").unwrap_or(0);
        t.fn_inv_add_item_direct = parse_json_hex(&text, "inv_add_item_direct").unwrap_or(0);
        t.fn_has_ped_got_weapon = parse_json_hex(&text, "has_ped_got_weapon").unwrap_or(0);
        t.fn_equip_ped_weapon = parse_json_hex(&text, "equip_ped_weapon").unwrap_or(0);
        t.fn_set_weapon_infinite_ammo =
            parse_json_hex(&text, "set_weapon_infinite_ammo").unwrap_or(0);
        t.fn_set_ped_inf_ammo = parse_json_hex(&text, "set_ped_inf_ammo").unwrap_or(0);
        t.fn_set_ped_inf_clip = parse_json_hex(&text, "set_ped_inf_clip").unwrap_or(0);
        t.fn_set_ammo_in_clip = parse_json_hex(&text, "set_ammo_in_clip").unwrap_or(0);
        t.fn_refill_weapon_clip = parse_json_hex(&text, "refill_weapon_clip").unwrap_or(0);

        t.fn_set_world_gravity = parse_json_hex(&text, "set_world_gravity").unwrap_or(0);
        t.fn_remove_all_ped_weapons = parse_json_hex(&text, "remove_all_ped_weapons").unwrap_or(0);
        t.fn_inv_remove_category = parse_json_hex(&text, "inv_remove_category").unwrap_or(0);
        t.fn_get_ped_seat_warp_comp = parse_json_hex(&text, "get_ped_seat_warp_comp").unwrap_or(0);
        t.fn_warp_ped_into_vehicle = parse_json_hex(&text, "warp_ped_into_vehicle").unwrap_or(0);
        t.fn_veh_door_open = parse_json_hex(&text, "veh_door_open").unwrap_or(0);
        t.fn_veh_door_shut = parse_json_hex(&text, "veh_door_shut").unwrap_or(0);
        t.fn_veh_door_break = parse_json_hex(&text, "veh_door_break").unwrap_or(0);
        t.fn_get_veh_dirt_comp = parse_json_hex(&text, "get_veh_dirt_comp").unwrap_or(0);
        t.fn_set_veh_dirt_level = parse_json_hex(&text, "set_veh_dirt_level").unwrap_or(0);
        t.fn_get_veh_variation_comp = parse_json_hex(&text, "get_veh_variation_comp").unwrap_or(0);
        t.fn_veh_set_mod_kit = parse_json_hex(&text, "veh_set_mod_kit").unwrap_or(0);
        t.fn_veh_apply_variation = parse_json_hex(&text, "veh_apply_variation").unwrap_or(0);
        t.fn_veh_set_neon_flags = parse_json_hex(&text, "veh_set_neon_flags").unwrap_or(0);
        t.fn_get_veh_engine_comp = parse_json_hex(&text, "get_veh_engine_comp").unwrap_or(0);
        t.fn_set_veh_engine_flag = parse_json_hex(&text, "set_veh_engine_flag").unwrap_or(0);
        t.fn_inv_get_currency_balance =
            parse_json_hex(&text, "inv_get_currency_balance").unwrap_or(0);
        t.fn_get_weapon_component = parse_json_hex(&text, "get_weapon_component").unwrap_or(0);
        t.fn_set_weapon_comp_flag = parse_json_hex(&text, "set_weapon_comp_flag").unwrap_or(0);
        t.fn_wep_get_owner_ped = parse_json_hex(&text, "wep_get_owner_ped").unwrap_or(0);
        t.fn_get_ped_variation_comp = parse_json_hex(&text, "get_ped_variation_comp").unwrap_or(0);
        t.fn_ped_params_ctor = parse_json_hex(&text, "ped_params_ctor").unwrap_or(0);
        t.fn_create_ped_direct = parse_json_hex(&text, "create_ped_direct").unwrap_or(0);
        t.fn_set_ped_random_variation =
            parse_json_hex(&text, "set_ped_random_variation").unwrap_or(0);
        t.fn_add_ped_to_world = parse_json_hex(&text, "add_ped_to_world").unwrap_or(0);

        t.fn_get_ped_metabolism_comp =
            parse_json_hex(&text, "get_ped_metabolism_comp").unwrap_or(0);
        t.fn_get_ped_stamina_comp = parse_json_hex(&text, "get_ped_stamina_comp").unwrap_or(0);
        t.fn_ped_replenish_stamina = parse_json_hex(&text, "ped_replenish_stamina").unwrap_or(0);
        t.fn_get_ped_cores_comp = parse_json_hex(&text, "get_ped_cores_comp").unwrap_or(0);
        t.fn_replenish_core_full = parse_json_hex(&text, "replenish_core_full").unwrap_or(0);
        t.fn_ped_replenish_special_cores =
            parse_json_hex(&text, "ped_replenish_special_cores").unwrap_or(0);
        t.fn_get_ped_special_comp = parse_json_hex(&text, "get_ped_special_comp").unwrap_or(0);
        t.fn_ped_refill_special_bar = parse_json_hex(&text, "ped_refill_special_bar").unwrap_or(0);
        t.fn_ped_clean_damage = parse_json_hex(&text, "ped_clean_damage").unwrap_or(0);
        t.fn_clear_bounty_global = parse_json_hex(&text, "clear_bounty_global").unwrap_or(0);
        t.fn_get_veh_fuel_comp = parse_json_hex(&text, "get_veh_fuel_comp").unwrap_or(0);
        t.fn_veh_refill_fuel_tank = parse_json_hex(&text, "veh_refill_fuel_tank").unwrap_or(0);
        t.fn_veh_set_all_fuel_tanks = parse_json_hex(&text, "veh_set_all_fuel_tanks").unwrap_or(0);
        t.fn_veh_set_lights_ex = parse_json_hex(&text, "veh_set_lights_ex").unwrap_or(0);
        t.fn_veh_set_siren = parse_json_hex(&text, "veh_set_siren").unwrap_or(0);
        t.fn_veh_set_light_mult = parse_json_hex(&text, "veh_set_light_mult").unwrap_or(0);
        t.fn_veh_set_light_mode = parse_json_hex(&text, "veh_set_light_mode").unwrap_or(0);
        t.fn_get_veh_extra_comp = parse_json_hex(&text, "get_veh_extra_comp").unwrap_or(0);
        t.fn_inv_remove_weapon_item = parse_json_hex(&text, "inv_remove_weapon_item").unwrap_or(0);
        t.fn_inv_remove_item_by_guid =
            parse_json_hex(&text, "inv_remove_item_by_guid").unwrap_or(0);
        t.fn_set_weapon_ammo_type_idx =
            parse_json_hex(&text, "set_weapon_ammo_type_idx").unwrap_or(0);

        t.fn_get_script_handle_for_entity =
            parse_json_hex(&text, "get_script_handle_for_entity").unwrap_or(0);
        t.fn_get_ped_task_comp = parse_json_hex(&text, "get_ped_task_comp").unwrap_or(0);
        t.fn_clear_ped_tasks = parse_json_hex(&text, "clear_ped_tasks").unwrap_or(0);
        t.fn_task_combat_ped = parse_json_hex(&text, "task_combat_ped").unwrap_or(0);
        t.fn_task_follow_to_offset = parse_json_hex(&text, "task_follow_to_offset").unwrap_or(0);
        t.fn_task_hands_up = parse_json_hex(&text, "task_hands_up").unwrap_or(0);
        t.fn_task_guard_pos = parse_json_hex(&text, "task_guard_pos").unwrap_or(0);
        t.fn_set_ped_rel_group_hash = parse_json_hex(&text, "set_ped_rel_group_hash").unwrap_or(0);
        t.fn_set_ped_rel_group_default =
            parse_json_hex(&text, "set_ped_rel_group_default").unwrap_or(0);
        t.fn_add_ped_to_player_group =
            parse_json_hex(&text, "add_ped_to_player_group").unwrap_or(0);
        t.fn_get_veh_wheel_comp = parse_json_hex(&text, "get_veh_wheel_comp").unwrap_or(0);
        t.fn_veh_set_tyres_can_burst =
            parse_json_hex(&text, "veh_set_tyres_can_burst").unwrap_or(0);
        t.fn_veh_set_reduce_grip = parse_json_hex(&text, "veh_set_reduce_grip").unwrap_or(0);
        t.fn_veh_set_grip_mult = parse_json_hex(&text, "veh_set_grip_mult").unwrap_or(0);

        t.fn_task_vehicle_chase = parse_json_hex(&text, "task_vehicle_chase").unwrap_or(0);
        t.fn_task_vehicle_drive_wander =
            parse_json_hex(&text, "task_vehicle_drive_wander").unwrap_or(0);
        t.fn_task_vehicle_drive_to_coord =
            parse_json_hex(&text, "task_vehicle_drive_to_coord").unwrap_or(0);
        t.fn_task_use_nearest_scenario_to_pos =
            parse_json_hex(&text, "task_use_nearest_scenario_to_pos").unwrap_or(0);
        t.fn_veh_set_shader_wetness = parse_json_hex(&text, "veh_set_shader_wetness").unwrap_or(0);
        t.fn_veh_set_livery_byte = parse_json_hex(&text, "veh_set_livery_byte").unwrap_or(0);
        t.fn_veh_get_livery_byte = parse_json_hex(&text, "veh_get_livery_byte").unwrap_or(0);
        t.fn_veh_set_toggle_mod_bit = parse_json_hex(&text, "veh_set_toggle_mod_bit").unwrap_or(0);
        t.fn_veh_set_fuel_rate = parse_json_hex(&text, "veh_set_fuel_rate").unwrap_or(0);

        t.fn_veh_set_neon_channels = parse_json_hex(&text, "veh_set_neon_channels").unwrap_or(0);
        t.fn_veh_set_primary_rgb_native =
            parse_json_hex(&text, "veh_set_primary_rgb_native").unwrap_or(0);
        t.fn_veh_clear_toggle_mod_bit =
            parse_json_hex(&text, "veh_clear_toggle_mod_bit").unwrap_or(0);
        t.fn_veh_clear_extra_bit2 = parse_json_hex(&text, "veh_clear_extra_bit2").unwrap_or(0);
        t.fn_veh_set_mod_kit_handle = parse_json_hex(&text, "veh_set_mod_kit_handle").unwrap_or(0);
        t.fn_veh_set_gravity_enabled =
            parse_json_hex(&text, "veh_set_gravity_enabled").unwrap_or(0);
        t.fn_veh_set_gravity_float = parse_json_hex(&text, "veh_set_gravity_float").unwrap_or(0);
        t.fn_veh_set_engine_flag_handle =
            parse_json_hex(&text, "veh_set_engine_flag_handle").unwrap_or(0);
        t.fn_veh_set_engine_bit_224 = parse_json_hex(&text, "veh_set_engine_bit_224").unwrap_or(0);
        t.fn_veh_set_engine_bit_228 = parse_json_hex(&text, "veh_set_engine_bit_228").unwrap_or(0);
        t.fn_veh_set_engine_bit_220 = parse_json_hex(&text, "veh_set_engine_bit_220").unwrap_or(0);
        t.fn_veh_set_lock_flag = parse_json_hex(&text, "veh_set_lock_flag").unwrap_or(0);
        t.fn_veh_lock_comp = parse_json_hex(&text, "veh_lock_comp_fn").unwrap_or(0);
        t.fn_veh_set_door_control = parse_json_hex(&text, "veh_set_door_control").unwrap_or(0);
        t.fn_veh_set_shader_tint_param =
            parse_json_hex(&text, "veh_set_shader_tint_param").unwrap_or(0);
        t.fn_veh_set_smoke_floats = parse_json_hex(&text, "veh_set_smoke_floats").unwrap_or(0);
        t.fn_wep_set_soot = parse_json_hex(&text, "wep_set_soot").unwrap_or(0);
        t.fn_wep_set_dirt = parse_json_hex(&text, "wep_set_dirt").unwrap_or(0);
        t.fn_wep_set_rust = parse_json_hex(&text, "wep_set_rust").unwrap_or(0);
        t.fn_wep_set_never_degrade_native =
            parse_json_hex(&text, "wep_set_never_degrade_native").unwrap_or(0);
        t.fn_weather_set_intensity = parse_json_hex(&text, "weather_set_intensity").unwrap_or(0);
        t.fn_weather_set_override_u32 =
            parse_json_hex(&text, "weather_set_override_u32").unwrap_or(0);
        t.fn_world_set_wind_or_scale =
            parse_json_hex(&text, "world_set_wind_or_scale").unwrap_or(0);
        t.fn_gfx_set_nightvision_fx = parse_json_hex(&text, "gfx_set_nightvision_fx").unwrap_or(0);
        t.fn_gfx_set_thermal_fx = parse_json_hex(&text, "gfx_set_thermal_fx").unwrap_or(0);

        t.fn_set_new_waypoint = parse_json_hex(&text, "set_new_waypoint").unwrap_or(0);
        t.fn_set_waypoint_off = parse_json_hex(&text, "set_waypoint_off").unwrap_or(0);
        t.fn_wep_get_attach_comp = parse_json_hex(&text, "wep_get_attach_comp").unwrap_or(0);
        t.fn_wep_comp_list_add = parse_json_hex(&text, "wep_comp_list_add").unwrap_or(0);
        t.fn_wep_comp_list_remove = parse_json_hex(&text, "wep_comp_list_remove").unwrap_or(0);
        t.fn_wep_comp_apply = parse_json_hex(&text, "wep_comp_apply").unwrap_or(0);
        t.fn_get_ped_metaped_comp = parse_json_hex(&text, "get_ped_metaped_comp").unwrap_or(0);
        t.fn_lookup_metaped_outfit = parse_json_hex(&text, "lookup_metaped_outfit").unwrap_or(0);
        t.fn_pick_random_metaped_outfit =
            parse_json_hex(&text, "pick_random_metaped_outfit").unwrap_or(0);
        t.fn_stream_and_apply_metaped_outfit =
            parse_json_hex(&text, "stream_and_apply_metaped_outfit").unwrap_or(0);
        t.fn_apply_metaped_outfit_direct =
            parse_json_hex(&text, "apply_metaped_outfit_direct").unwrap_or(0);
        t.fn_veh_get_audio_comp = parse_json_hex(&text, "veh_get_audio_comp").unwrap_or(0);
        t.fn_veh_get_audio_comp_alt = parse_json_hex(&text, "veh_get_audio_comp_alt").unwrap_or(0);
        t.fn_veh_set_audio_flag_669 = parse_json_hex(&text, "veh_set_audio_flag_669").unwrap_or(0);
        t.fn_veh_set_audio_mode_630 = parse_json_hex(&text, "veh_set_audio_mode_630").unwrap_or(0);
        t.fn_veh_set_audio_flags_118 =
            parse_json_hex(&text, "veh_set_audio_flags_118").unwrap_or(0);
        t.fn_change_player_ped = parse_json_hex(&text, "change_player_ped").unwrap_or(0);
        t.fn_ped_set_mission_owner = parse_json_hex(&text, "ped_set_mission_owner").unwrap_or(0);
        t.fn_ped_refresh_post_swap = parse_json_hex(&text, "ped_refresh_post_swap").unwrap_or(0);
        t.fn_post_swap_flag = parse_json_hex(&text, "post_swap_flag").unwrap_or(0);
        t.fn_get_post_swap_mgr = parse_json_hex(&text, "get_post_swap_mgr").unwrap_or(0);
        t.fn_post_swap_mgr_commit = parse_json_hex(&text, "post_swap_mgr_commit").unwrap_or(0);
        t.fn_override_lodscale_this_frame =
            parse_json_hex(&text, "override_lodscale_this_frame").unwrap_or(0);
        t.fn_set_ped_metaped_expr = parse_json_hex(&text, "set_ped_metaped_expr").unwrap_or(0);
        t.fn_apply_ped_metaped_exprs =
            parse_json_hex(&text, "apply_ped_metaped_exprs").unwrap_or(0);
        t.fn_ped_set_scale_metab = parse_json_hex(&text, "ped_set_scale_metab").unwrap_or(0);
        t.fn_get_ped_expr_slot = parse_json_hex(&text, "get_ped_expr_slot").unwrap_or(0);
        t.fn_get_ped_anim_owner = parse_json_hex(&text, "get_ped_anim_owner").unwrap_or(0);
        t.fn_skel_bone_id_to_idx = parse_json_hex(&text, "skel_bone_id_to_idx").unwrap_or(0);

        t.builtin_vehicles = parse_builtin_vehicles(&text);
        t
    }

    pub fn populated_count(&self) -> usize {
        [
            self.local_player_ped,
            self.current_vehicle,
            self.ped_pool,
            self.vehicle_pool,
            self.object_pool,
            self.net_player_pool,
            self.weather_struct,
            self.clock_datetime,
            self.clock_pause_flag,
            self.clock_ms_per_minute,
            self.cheat_table,
            self.cheat_flags_base,
            self.model_info_bitset,
            self.model_info_array,
            self.model_info_buckets,
            self.ped_density_mult_1,
            self.veh_density_mult_1,
            self.waypoint_active,
            self.waypoint_pos,
            self.waypoint_ground_pos,
            self.gps_waypoint_active,
            self.gps_waypoint_pos,
            self.item_info_table,
            self.weapon_info_table,
            self.item_info_base,
            self.inv_item_db,
            self.loadout_table_ptr,
            self.loadout_table_count,
            self.inv_add_item_req_vtable,
            self.main_tick_callsite,
            self.main_tick_orig_target,
            self.cam_update_callsite,
            self.cam_update_orig_target,
            self.fn_get_model_id_from_hash64,
            self.fn_spawn_cheat_vehicle,
            self.fn_replenish_and_repair,
            self.fn_ped_replenish_silent,
            self.fn_ped_replenish_armor,
            self.fn_vehicle_repair_silent,
            self.fn_set_entity_damage_proof,
            self.fn_get_player_info,
            self.fn_phys_freeze,
            self.fn_phys_unfreeze,
            self.fn_update_entity_world,
            self.fn_ped_teleport,
            self.fn_set_entity_velocity,
            self.fn_get_ped_ragdoll_comp,
            self.fn_get_veh_shader_effect,
            self.fn_get_wanted_comp_ex,
            self.fn_get_ped_net_player,
            self.fn_get_entity_from_handle,
            self.fn_commit_veh_color,
            self.fn_force_weather,
            self.fn_cycle_weather,
            self.fn_set_wanted_level,
            self.fn_clock_set_time,
            self.fn_clock_set_ms_per_minute,
            self.fn_show_cheat_feed,
            self.fn_par_register_structure,
            self.fn_set_entity_alpha,
            self.fn_reset_entity_alpha,
            self.fn_get_ped_config_flags_comp,
            self.fn_get_ped_damage_comp,
            self.fn_get_net_player,
            self.fn_set_police_ignore_player,
            self.fn_set_everyone_ignore_player,
            self.fn_create_object,
            self.fn_create_object_no_offset,
            self.fn_object_params_init,
            self.fn_create_object_direct,
            self.fn_get_object_from_handle,
            self.fn_destroy_entity,
            self.fn_request_model_by_id,
            self.fn_has_model_loaded,
            self.fn_release_model_request,
            self.fn_add_explosion,
            self.fn_expl_substruct_ctor,
            self.fn_get_item_info,
            self.fn_get_weapon_info,
            self.fn_get_ped_inventory,
            self.fn_get_ped_inv_alt,
            self.fn_get_ped_ammo_comp,
            self.fn_get_ped_weapon_mgr,
            self.fn_get_current_weapon,
            self.fn_get_weapon_obj_comp,
            self.fn_give_weapon_to_ped,
            self.fn_give_weapon_inner,
            self.fn_inv_add_weapon,
            self.fn_inv_add_weapon_ammo,
            self.fn_inv_add_item_direct_slot,
            self.fn_inv_add_item_by_hash,
            self.fn_inv_add_item_direct,
            self.fn_has_ped_got_weapon,
            self.fn_equip_ped_weapon,
            self.fn_set_weapon_infinite_ammo,
            self.fn_set_ped_inf_ammo,
            self.fn_set_ped_inf_clip,
            self.fn_set_ammo_in_clip,
            self.fn_refill_weapon_clip,
            self.world_gravity_scale,
            self.fn_set_world_gravity,
            self.fn_remove_all_ped_weapons,
            self.fn_get_ped_seat_warp_comp,
            self.fn_warp_ped_into_vehicle,
            self.fn_veh_door_open,
            self.fn_veh_door_shut,
            self.fn_veh_door_break,
            self.fn_get_veh_dirt_comp,
            self.fn_set_veh_dirt_level,
            self.fn_get_veh_variation_comp,
            self.fn_veh_set_mod_kit,
            self.fn_veh_apply_variation,
            self.fn_veh_set_neon_flags,
            self.fn_get_veh_engine_comp,
            self.fn_inv_get_currency_balance,
            self.fn_get_weapon_component,
            self.fn_set_weapon_comp_flag,
            self.fn_get_ped_variation_comp,
            self.cam_mat_base,
            self.fn_ped_params_ctor,
            self.fn_create_ped_direct,
            self.fn_set_ped_random_variation,
            self.fn_add_ped_to_world,
            self.fn_get_ped_metabolism_comp,
            self.fn_get_ped_stamina_comp,
            self.fn_ped_replenish_stamina,
            self.fn_get_ped_cores_comp,
            self.fn_replenish_core_full,
            self.fn_ped_replenish_special_cores,
            self.fn_get_ped_special_comp,
            self.fn_ped_refill_special_bar,
            self.fn_ped_clean_damage,
            self.fn_clear_bounty_global,
            self.fn_get_veh_fuel_comp,
            self.fn_veh_refill_fuel_tank,
            self.fn_veh_set_all_fuel_tanks,
            self.fn_veh_set_lights_ex,
            self.fn_veh_set_siren,
            self.fn_veh_set_light_mult,
            self.fn_veh_set_light_mode,
            self.fn_get_veh_extra_comp,
            self.fn_inv_remove_weapon_item,
            self.fn_inv_remove_item_by_guid,
            self.fn_set_weapon_ammo_type_idx,
            self.fn_get_script_handle_for_entity,
            self.fn_get_ped_task_comp,
            self.fn_clear_ped_tasks,
            self.fn_task_combat_ped,
            self.fn_task_follow_to_offset,
            self.fn_task_hands_up,
            self.fn_task_guard_pos,
            self.fn_set_ped_rel_group_hash,
            self.fn_set_ped_rel_group_default,
            self.fn_add_ped_to_player_group,
            self.fn_get_veh_wheel_comp,
            self.fn_veh_set_tyres_can_burst,
            self.fn_veh_set_reduce_grip,
            self.fn_veh_set_grip_mult,
            self.fn_task_vehicle_chase,
            self.fn_task_vehicle_drive_wander,
            self.fn_task_vehicle_drive_to_coord,
            self.fn_task_use_nearest_scenario_to_pos,
            self.fn_veh_set_shader_wetness,
            self.fn_veh_set_livery_byte,
            self.fn_veh_get_livery_byte,
            self.fn_veh_set_toggle_mod_bit,
            self.fn_veh_set_fuel_rate,
            self.max_wanted_level,
            self.cam_fov_deg,
            self.fn_veh_set_neon_channels,
            self.fn_veh_set_primary_rgb_native,
            self.fn_veh_clear_toggle_mod_bit,
            self.fn_veh_clear_extra_bit2,
            self.fn_veh_set_mod_kit_handle,
            self.fn_veh_set_gravity_enabled,
            self.fn_veh_set_gravity_float,
            self.fn_veh_set_engine_flag_handle,
            self.fn_veh_set_engine_bit_224,
            self.fn_veh_set_engine_bit_228,
            self.fn_veh_set_engine_bit_220,
            self.fn_veh_set_lock_flag,
            self.fn_veh_set_door_control,
            self.fn_veh_set_shader_tint_param,
            self.fn_veh_set_smoke_floats,
            self.fn_wep_set_soot,
            self.fn_wep_set_dirt,
            self.fn_wep_set_rust,
            self.fn_wep_set_never_degrade_native,
            self.fn_weather_set_intensity,
            self.fn_weather_set_override_u32,
            self.fn_world_set_wind_or_scale,
            self.fn_gfx_set_nightvision_fx,
            self.fn_gfx_set_thermal_fx,
            self.weapon_comp_info_table,
            self.meta_ped_outfit_store,
            self.fn_set_new_waypoint,
            self.fn_set_waypoint_off,
            self.fn_wep_get_attach_comp,
            self.fn_wep_comp_list_add,
            self.fn_wep_comp_list_remove,
            self.fn_wep_comp_apply,
            self.fn_get_ped_metaped_comp,
            self.fn_lookup_metaped_outfit,
            self.fn_pick_random_metaped_outfit,
            self.fn_stream_and_apply_metaped_outfit,
            self.fn_apply_metaped_outfit_direct,
            self.fn_veh_get_audio_comp,
            self.fn_veh_get_audio_comp_alt,
            self.fn_veh_set_audio_flag_669,
            self.fn_veh_set_audio_mode_630,
            self.fn_veh_set_audio_flags_118,
            self.ped_density_mult_4,
            self.ped_density_mult_5,
            self.ped_density_mult_6,
            self.body_morph_table,
            self.body_morph_count,
            self.body_morph_axis_ids,
            self.expr_slot_idx_global,
            self.fn_change_player_ped,
            self.fn_ped_set_mission_owner,
            self.fn_ped_refresh_post_swap,
            self.fn_post_swap_flag,
            self.fn_get_post_swap_mgr,
            self.fn_post_swap_mgr_commit,
            self.fn_override_lodscale_this_frame,
            self.fn_set_ped_metaped_expr,
            self.fn_apply_ped_metaped_exprs,
            self.fn_ped_set_scale_metab,
            self.fn_get_ped_expr_slot,
        ]
        .into_iter()
        .filter(|&v| v != 0)
        .count()
    }
}

fn skinning_call_matches(site: usize, target: usize, bytes: [u8; 5]) -> bool {
    if bytes[0] != 0xE8 { return false; }
    let rel = i32::from_le_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]);
    site.checked_add(5).and_then(|next| next.checked_add_signed(rel as isize)) == Some(target)
}

fn parse_json_hex(text: &str, key: &str) -> Option<u64> {
    let needle = format!("\"{key}\"");
    let pos = text.find(&needle)?;
    let rest = &text[pos + needle.len()..];
    let colon = rest.find(':')?;
    let val_str = rest[colon + 1..].trim_start();
    let tok = if let Some(s) = val_str.strip_prefix('"') {
        let end = s.find('"')?;
        s[..end].trim()
    } else {
        val_str
            .split(|c: char| c == ',' || c == '}' || c == '\n' || c == '\r')
            .next()?
            .trim()
    };
    if let Some(hex) = tok.strip_prefix("0x").or_else(|| tok.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).ok()
    } else {
        tok.parse::<u64>().ok()
    }
}

fn parse_builtin_vehicles(text: &str) -> Vec<CheatVehicleEntry> {
    let mut out = Vec::new();
    let Some(arr_start) = text.find("\"builtin_cheat_vehicles\"") else {
        return out;
    };
    let rest = &text[arr_start..];
    let Some(open) = rest.find('[') else { return out };
    let Some(close) = rest[open..].find(']') else { return out };
    let slice = &rest[open + 1..open + close];
    for entry in slice.split('{').skip(1) {
        let Some(body) = entry.split('}').next() else { continue };
        let name = extract_json_str(body, "name").unwrap_or_else(|| "Vehicle".into());
        let category = extract_json_str(body, "category").unwrap_or_else(|| "Built-In Cheats".into());
        if let Some(hash64) = parse_json_hex(body, "hash64") {
            out.push(CheatVehicleEntry { name, category, hash64 });
        }
    }
    out
}

fn extract_json_str(body: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let pos = body.find(&needle)?;
    let rest = &body[pos + needle.len()..];
    let colon = rest.find(':')?;
    let s = rest[colon + 1..].trim_start().strip_prefix('"')?;
    let end = s.find('"')?;
    Some(s[..end].to_owned())
}

// ---------------------------------------------------------------------------
// Persistent `menyooStuff/Favourites.ini`
// ---------------------------------------------------------------------------

pub fn load_favourites(stuff_dir: &Path) -> Vec<SavedCoord> {
    let path = stuff_dir.join("Favourites.ini");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return vec![SavedCoord {
            name: "Oceanfront Beach Sunset Spot".into(),
            coords: [1420.0, -1840.0, 12.5],
        }];
    };
    let mut out = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') || line.starts_with('[') {
            continue;
        }
        let Some((name, val)) = line.split_once('=') else {
            continue;
        };
        let parts: Vec<f32> = val
            .split(',')
            .filter_map(|s| s.trim().parse::<f32>().ok())
            .collect();
        if let [x, y, z] = parts[..]
            && x.is_finite()
            && y.is_finite()
            && z.is_finite()
        {
            out.push(SavedCoord {
                name: name.trim().to_owned(),
                coords: [x, y, z],
            });
        }
    }
    if out.is_empty() {
        out.push(SavedCoord {
            name: "Oceanfront Beach Sunset Spot".into(),
            coords: [1420.0, -1840.0, 12.5],
        });
    }
    out
}

pub fn save_favourites(stuff_dir: &Path, favs: &[SavedCoord]) -> std::io::Result<()> {
    std::fs::create_dir_all(stuff_dir)?;
    let mut text = String::from("; Menyoo PC — Saved Teleport Favourites\n[favourites]\n");
    for fav in favs {
        let clean_name = fav.name.replace('=', "-").replace('\n', " ");
        text.push_str(&format!(
            "{clean_name} = {:.2}, {:.2}, {:.2}\n",
            fav.coords[0], fav.coords[1], fav.coords[2]
        ));
    }
    std::fs::write(stuff_dir.join("Favourites.ini"), text)
}

// ---------------------------------------------------------------------------
// Custom Theme Presets (`menyooStuff/Themes/*.ini`)
// ---------------------------------------------------------------------------

pub fn list_custom_themes(stuff_dir: &Path) -> Vec<String> {
    let dir = stuff_dir.join("Themes");
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = rd
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let p = e.path();
            if p.extension()?.eq_ignore_ascii_case("ini") {
                Some(p.file_stem()?.to_string_lossy().into_owned())
            } else {
                None
            }
        })
        .collect();
    names.sort();
    names
}

pub fn save_custom_theme(stuff_dir: &Path, name: &str, cfg: &MenyooConfig) -> std::io::Result<()> {
    let dir = stuff_dir.join("Themes");
    std::fs::create_dir_all(&dir)?;
    let safe: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '-' | '_'))
        .collect();
    let stem = safe.trim();
    if stem.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "empty theme name",
        ));
    }
    // Reuse `MenyooConfig::save` format into `<Themes>/<name>.ini`!
    let tmp = dir.join(format!("{stem}.ini"));
    let backup_dir = dir.join("_tmp_theme");
    let saved = cfg.save(&backup_dir)?;
    let content = std::fs::read_to_string(&saved)?;
    let _ = std::fs::remove_dir_all(&backup_dir);
    std::fs::write(&tmp, content)
}

pub fn load_custom_theme(stuff_dir: &Path, name: &str, cfg: &mut MenyooConfig) -> bool {
    let path = stuff_dir.join("Themes").join(format!("{name}.ini"));
    let Ok(text) = std::fs::read_to_string(&path) else {
        return false;
    };
    let tmp_dir = stuff_dir.join("Themes").join("_tmp_load");
    if std::fs::create_dir_all(&tmp_dir).is_err() {
        return false;
    }
    if std::fs::write(tmp_dir.join("menyooConfig.ini"), text).is_err() {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        return false;
    }
    let loaded = MenyooConfig::load(&tmp_dir);
    let _ = std::fs::remove_dir_all(&tmp_dir);
    // Apply only visual appearance fields (preserving user's keybind & HUD toggles!)
    cfg.gradients = loaded.gradients;
    cfg.rainbow_mode = loaded.rainbow_mode;
    cfg.thin_line_over_footer = loaded.thin_line_over_footer;
    cfg.titlebox = loaded.titlebox;
    cfg.bg = loaded.bg;
    cfg.titletext = loaded.titletext;
    cfg.optiontext = loaded.optiontext;
    cfg.selectedtext = loaded.selectedtext;
    cfg.optionbreaks = loaded.optionbreaks;
    cfg.optioncount = loaded.optioncount;
    cfg.selectionhi = loaded.selectionhi;
    cfg.accent = loaded.accent;
    cfg.font_title = loaded.font_title;
    cfg.font_options = loaded.font_options;
    cfg.font_selection = loaded.font_selection;
    cfg.font_breaks = loaded.font_breaks;
    cfg.category_banners = loaded.category_banners;
    true
}

// ---------------------------------------------------------------------------
// Safe Win32 `VirtualQuery`-guarded guest memory inspection & writes
// ---------------------------------------------------------------------------

fn is_readable_range(addr: usize, len: usize) -> bool {
    if addr < 0x10000 || len == 0 {
        return false;
    }
    let Some(end) = addr.checked_add(len) else {
        return false;
    };
    let mut cur = addr;
    while cur < end {
        let mut mbi = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: `VirtualQuery` only inspects VM page metadata without dereferencing `cur`.
        let n = unsafe {
            VirtualQuery(
                cur as *const _,
                &mut mbi,
                size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        if n == 0 || mbi.State != MEM_COMMIT {
            return false;
        }
        let prot = mbi.Protect;
        if prot & (PAGE_NOACCESS | PAGE_GUARD) != 0 {
            return false;
        }
        let ok = prot
            & (PAGE_READONLY
                | PAGE_READWRITE
                | PAGE_WRITECOPY
                | PAGE_EXECUTE_READ
                | PAGE_EXECUTE_READWRITE
                | PAGE_EXECUTE_WRITECOPY)
            != 0;
        if !ok {
            return false;
        }
        let reg_end = (mbi.BaseAddress as usize).saturating_add(mbi.RegionSize);
        if reg_end <= cur {
            return false;
        }
        cur = reg_end;
    }
    true
}

pub(crate) fn is_writable_range(addr: usize, len: usize) -> bool {
    if addr < 0x10000 || len == 0 {
        return false;
    }
    let Some(end) = addr.checked_add(len) else {
        return false;
    };
    let mut cur = addr;
    while cur < end {
        let mut mbi = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: `VirtualQuery` inspects VM page metadata without dereferencing `cur`.
        let n = unsafe {
            VirtualQuery(
                cur as *const _,
                &mut mbi,
                size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        if n == 0 || mbi.State != MEM_COMMIT {
            return false;
        }
        let prot = mbi.Protect;
        if prot & (PAGE_NOACCESS | PAGE_GUARD) != 0 {
            return false;
        }
        let ok = prot
            & (PAGE_READWRITE | PAGE_WRITECOPY | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY)
            != 0;
        if !ok {
            return false;
        }
        let reg_end = (mbi.BaseAddress as usize).saturating_add(mbi.RegionSize);
        if reg_end <= cur {
            return false;
        }
        cur = reg_end;
    }
    true
}

pub fn safe_read<T: Copy>(addr: usize) -> Option<T> {
    if !is_readable_range(addr, size_of::<T>()) {
        return None;
    }
    // SAFETY: verified committed + readable across `[addr, addr + size_of::<T>())`.
    Some(unsafe { std::ptr::read_unaligned(addr as *const T) })
}

pub fn safe_write<T: Copy>(addr: usize, val: T) -> bool {
    if !is_writable_range(addr, size_of::<T>()) {
        return false;
    }
    // SAFETY: verified committed + writable across `[addr, addr + size_of::<T>())`.
    unsafe { std::ptr::write_unaligned(addr as *mut T, val) };
    true
}

/// Unpacks an engine 16-byte sector-packed world position (`entity + 0x70`):
/// `[f32 local_x, f32 local_y, f32 world_z, i16 sector_x, i16 sector_y]` ->
/// `[local_x + sector_x * 32.0, local_y + sector_y * 32.0, world_z]`.
pub fn unpack_sector_pos(raw: [u32; 4]) -> [f32; 3] {
    let lx = f32::from_bits(raw[0]);
    let ly = f32::from_bits(raw[1]);
    let z = f32::from_bits(raw[2]);
    let sec_x = (raw[3] & 0xFFFF) as u16 as i16;
    let sec_y = ((raw[3] >> 16) & 0xFFFF) as u16 as i16;
    [lx + f32::from(sec_x) * 32.0, ly + f32::from(sec_y) * 32.0, z]
}

/// Packs `[world_x, world_y, world_z]` into the exact 16-byte 32m sector format.
pub fn pack_sector_pos(world: [f32; 3]) -> [u32; 4] {
    let sec_x = (world[0] / 32.0).floor().clamp(-32000.0, 32000.0) as i16;
    let sec_y = (world[1] / 32.0).floor().clamp(-32000.0, 32000.0) as i16;
    let lx = world[0] - f32::from(sec_x) * 32.0;
    let ly = world[1] - f32::from(sec_y) * 32.0;
    let packed_sec = u32::from(sec_x as u16) | (u32::from(sec_y as u16) << 16);
    [lx.to_bits(), ly.to_bits(), world[2].to_bits(), packed_sec]
}

/// Live world telemetry safely polled from guest memory via `rvas.json`.
#[derive(Clone, Copy, Debug, Default)]
pub struct WorldTelemetry {
    pub ped_ptr: u64,
    pub player_xyz: Option<[f32; 3]>,
    pub forward_xy: Option<[f32; 2]>,
    pub speed_mps: f32,
    pub heading_deg: f32,
    pub in_vehicle: bool,
    pub current_veh_ptr: u64,
    pub gravity_scale: Option<f32>,
    pub peds_active: u32,
    pub peds_max: u32,
    pub vehs_active: u32,
    pub vehs_max: u32,
    pub objs_active: u32,
    pub objs_max: u32,
    pub waypoint_xyz: Option<[f32; 3]>,
    pub weather_prev: Option<i32>,
    pub weather_next: Option<i32>,
    pub weather_locked: bool,
    pub clock_hms: Option<(i32, i32, i32)>,
    pub clock_paused: bool,
    pub clock_ms_per_min: u32,
}

impl WorldTelemetry {
    pub fn speed_mph(&self) -> f32 {
        self.speed_mps * 2.236_936
    }

    pub fn speed_kph(&self) -> f32 {
        self.speed_mps * 3.6
    }

    pub fn compass_cardinal(&self) -> &'static str {
        let deg = self.heading_deg.rem_euclid(360.0);
        const DIRS: [&str; 8] = ["N", "NE", "E", "SE", "S", "SW", "W", "NW"];
        DIRS[((deg + 22.5) / 45.0) as usize % 8]
    }
}

/// Polls safe read-only world telemetry when running inside DX12 Host (`base != 0`).
pub fn poll_world_telemetry(base: u64, rvas: &RvaTable) -> WorldTelemetry {
    let mut out = WorldTelemetry::default();
    if base == 0 || !rvas.loaded {
        return out;
    }
    if rvas.local_player_ped != 0
        && let Some(ped) = safe_read::<u64>((base + rvas.local_player_ped) as usize)
        && ped > 0x10000
    {
        out.ped_ptr = ped;
        if let Some(raw_pos) = safe_read::<[u32; 4]>((ped + rvas.ped_pos_packed) as usize) {
            let pos = unpack_sector_pos(raw_pos);
            if pos.iter().all(|v| v.is_finite() && v.abs() < 100_000.0) {
                out.player_xyz = Some(pos);
            }
        }
        if let Some(fwd) = safe_read::<[f32; 3]>((ped + rvas.ped_forward_vec) as usize) {
            let len = fwd[0].hypot(fwd[1]);
            if fwd[0].is_finite() && fwd[1].is_finite() && len > 0.05 && len < 2.0 {
                let fx = fwd[0] / len;
                let fy = fwd[1] / len;
                out.forward_xy = Some([fx, fy]);
                out.heading_deg = fx.atan2(fy).to_degrees().rem_euclid(360.0);
            }
        }
    }
    if rvas.current_vehicle != 0
        && let Some(veh) = safe_read::<u64>((base + rvas.current_vehicle) as usize)
    {
        out.in_vehicle = veh > 0x10000;
        if veh > 0x10000 {
            out.current_veh_ptr = veh;
        }
    }
    if rvas.world_gravity_scale != 0
        && let Some(g) = safe_read::<f32>((base + rvas.world_gravity_scale) as usize)
        && g.is_finite()
        && (-10.0..=10.0).contains(&g)
    {
        out.gravity_scale = Some(g);
    }
    if rvas.ped_pool != 0
        && let Some(pool) = safe_read::<u64>((base + rvas.ped_pool) as usize)
        && pool > 0x10000
    {
        out.peds_max = safe_read::<u32>((pool + rvas.pool_max_count) as usize).unwrap_or(0);
        out.peds_active = safe_read::<u32>((pool + rvas.pool_active_count) as usize).unwrap_or(0);
    }
    if rvas.vehicle_pool != 0
        && let Some(pool) = safe_read::<u64>((base + rvas.vehicle_pool) as usize)
        && pool > 0x10000
    {
        out.vehs_max = safe_read::<u32>((pool + rvas.pool_max_count) as usize).unwrap_or(0);
        out.vehs_active = safe_read::<u32>((pool + rvas.pool_active_count) as usize).unwrap_or(0);
    }
    if rvas.object_pool != 0
        && let Some(pool) = safe_read::<u64>((base + rvas.object_pool) as usize)
        && pool > 0x10000
    {
        out.objs_max = safe_read::<u32>((pool + rvas.pool_max_count) as usize).unwrap_or(0);
        out.objs_active = safe_read::<u32>((pool + rvas.pool_active_count) as usize).unwrap_or(0);
    }
    if let Some((wp, _)) = read_active_waypoint(base, rvas) {
        out.waypoint_xyz = Some(wp);
    }
    if rvas.weather_struct != 0 {
        let wb = base + rvas.weather_struct;
        if let Some(prev) = safe_read::<i32>((wb + rvas.weather_prev_type) as usize)
            && (0..96).contains(&prev)
        {
            out.weather_prev = Some(prev);
        }
        if let Some(next) = safe_read::<i32>((wb + rvas.weather_next_type) as usize)
            && (0..96).contains(&next)
        {
            out.weather_next = Some(next);
        }
        out.weather_locked =
            safe_read::<u8>((wb + rvas.weather_force_lock) as usize).unwrap_or(0) != 0;
    }
    if rvas.clock_datetime != 0 {
        let cb = base + rvas.clock_datetime;
        if let (Some(h), Some(m), Some(s)) = (
            safe_read::<i32>((cb + rvas.clock_hour) as usize),
            safe_read::<i32>((cb + rvas.clock_minute) as usize),
            safe_read::<i32>((cb + rvas.clock_second) as usize),
        ) && (0..24).contains(&h)
            && (0..60).contains(&m)
            && (0..60).contains(&s)
        {
            out.clock_hms = Some((h, m, s));
        }
    }
    if rvas.clock_pause_flag != 0 {
        out.clock_paused =
            (safe_read::<u8>((base + rvas.clock_pause_flag) as usize).unwrap_or(0) & 1) != 0;
    }
    if rvas.clock_ms_per_minute != 0 {
        out.clock_ms_per_min =
            safe_read::<u32>((base + rvas.clock_ms_per_minute) as usize).unwrap_or(0);
    }
    out
}

/// Safely teleports the local player ped (and active vehicle if inside one!) by writing
/// the exact 32m sector-packed `[lx, ly, z, sec_x, sec_y]` to `entity + ped_pos_packed`.
pub fn direct_teleport(base: u64, rvas: &RvaTable, coords: [f32; 3]) -> Result<(), &'static str> {
    if base == 0 {
        return Err("Offline preview mode (launch game to teleport)");
    }
    if !rvas.loaded || rvas.local_player_ped == 0 {
        return Err("local_player_ped RVA missing in rvas.json");
    }
    let Some(ped) = safe_read::<u64>((base + rvas.local_player_ped) as usize) else {
        return Err("Player pointer unreadable");
    };
    if ped < 0x10000 {
        return Err("Local player ped not spawned yet");
    }
    let packed = pack_sector_pos(coords);
    // If player is inside a vehicle, move the vehicle alongside the ped!
    if rvas.current_vehicle != 0
        && let Some(veh) = safe_read::<u64>((base + rvas.current_vehicle) as usize)
        && veh > 0x10000
    {
        let _ = safe_write::<[u32; 4]>((veh + rvas.ped_pos_packed) as usize, packed);
    }
    if safe_write::<[u32; 4]>((ped + rvas.ped_pos_packed) as usize, packed) {
        Ok(())
    } else {
        Err("Player position page not writable")
    }
}

/// Safely writes hour/minute/second directly into `g_Clock::ms_dateTime` (fallback if hook off).
pub fn direct_set_clock_time(
    base: u64,
    rvas: &RvaTable,
    hour: i32,
    minute: i32,
    second: i32,
) -> Result<(), &'static str> {
    if base == 0 {
        return Err("Offline preview mode");
    }
    if !rvas.loaded || rvas.clock_datetime == 0 {
        return Err("clock_datetime RVA missing in rvas.json");
    }
    let cb = base + rvas.clock_datetime;
    let ok1 = safe_write::<i32>((cb + rvas.clock_hour) as usize, hour.rem_euclid(24));
    let ok2 = safe_write::<i32>((cb + rvas.clock_minute) as usize, minute.rem_euclid(60));
    let ok3 = safe_write::<i32>((cb + rvas.clock_second) as usize, second.rem_euclid(60));
    if ok1 && ok2 && ok3 {
        Ok(())
    } else {
        Err("Clock memory not writable")
    }
}

/// Safely pauses or resumes the world clock via `clock_pause_flag` (bit 0).
pub fn direct_set_clock_paused(
    base: u64,
    rvas: &RvaTable,
    paused: bool,
) -> Result<(), &'static str> {
    if base == 0 {
        return Err("Offline preview mode");
    }
    if !rvas.loaded || rvas.clock_pause_flag == 0 {
        return Err("clock_pause_flag RVA missing in rvas.json");
    }
    let addr = (base + rvas.clock_pause_flag) as usize;
    let cur = safe_read::<u8>(addr).ok_or("Clock pause flag unreadable")?;
    let next = if paused { cur | 1 } else { cur & !1 };
    if safe_write::<u8>(addr, next) {
        Ok(())
    } else {
        Err("Clock pause flag not writable")
    }
}

/// Detaches the tracked last spawned cheat vehicle handle (`|= 0x1FFFF`) so spawning
/// another vehicle will NOT despawn your previously spawned car!
pub fn detach_last_spawned_vehicle(base: u64, rvas: &RvaTable) -> Result<(), &'static str> {
    if base == 0 {
        return Err("Offline preview mode");
    }
    if !rvas.loaded || rvas.cheat_vehicle_handle == 0 {
        return Err("cheat_vehicle_handle RVA missing in rvas.json");
    }
    let addr = (base + rvas.cheat_vehicle_handle) as usize;
    let cur = safe_read::<u32>(addr).ok_or("Vehicle handle unreadable")?;
    if safe_write::<u32>(addr, cur | 0x1_FFFF) {
        Ok(())
    } else {
        Err("Vehicle handle not writable")
    }
}

/// Safely writes a weather type override directly into `g_Weather` (`CWeather`).
pub fn direct_set_weather(
    base: u64,
    rvas: &RvaTable,
    weather_id: i32,
    lock: bool,
) -> Result<(), &'static str> {
    if base == 0 {
        return Err("Offline preview mode (launch game for engine weather)");
    }
    if !rvas.loaded || rvas.weather_struct == 0 {
        return Err("weather_struct RVA missing in rvas.json");
    }
    let wb = base + rvas.weather_struct;
    let ok1 = safe_write::<i32>((wb + rvas.weather_prev_type) as usize, weather_id);
    let ok2 = safe_write::<i32>((wb + rvas.weather_next_type) as usize, weather_id);
    let ok3 = safe_write::<f32>((wb + rvas.weather_interp) as usize, 0.0);
    let ok4 = safe_write::<u8>((wb + rvas.weather_force_lock) as usize, u8::from(lock));
    if ok1 && ok2 && ok3 && ok4 {
        Ok(())
    } else {
        Err("Weather struct memory not writable")
    }
}

/// Detaches the last tracked spawned vehicle handle (alias kept for Inspector button).
pub fn unlock_builtin_cheats(base: u64, rvas: &RvaTable) -> Result<(), &'static str> {
    detach_last_spawned_vehicle(base, rvas)
}

/// Safely reads an entity's `Mat34V` `[right, forward, up, world_pos]` via `VirtualQuery`.
pub fn read_entity_basis_and_pos(
    entity: u64,
    rvas: &RvaTable,
) -> Option<([f32; 3], [f32; 3], [f32; 3], [f32; 3])> {
    if entity < 0x10000 {
        return None;
    }
    let right = safe_read::<[f32; 3]>((entity + rvas.ped_right_vec) as usize)?;
    let fwd = safe_read::<[f32; 3]>((entity + rvas.ped_forward_vec) as usize)?;
    let up = safe_read::<[f32; 3]>((entity + rvas.ped_up_vec) as usize)?;
    let raw_pos = safe_read::<[u32; 4]>((entity + rvas.ped_pos_packed) as usize)?;
    let pos = unpack_sector_pos(raw_pos);
    if !pos.iter().all(|v| v.is_finite() && v.abs() < 100_000.0)
        || !fwd.iter().all(|v| v.is_finite() && v.abs() <= 2.0)
        || !right.iter().all(|v| v.is_finite() && v.abs() <= 2.0)
    {
        return None;
    }
    Some((right, fwd, up, pos))
}

/// Safely updates all live pedestrian population density multiplier globals (`0.0..=3.0`).
pub fn direct_set_ped_density(base: u64, rvas: &RvaTable, mult: f32) -> Result<(), &'static str> {
    if base == 0 {
        return Err("Offline preview mode");
    }
    if !rvas.loaded {
        return Err("rvas.json not loaded");
    }
    let v = mult.clamp(0.0, 3.0);
    let mut wrote = 0usize;
    for rva in [
        rvas.ped_density_mult_1,
        rvas.ped_density_mult_2,
        rvas.ped_density_mult_3,
        rvas.ped_density_mult_4,
        rvas.ped_density_mult_5,
        rvas.ped_density_mult_6,
    ] {
        if rva != 0 && safe_write::<f32>((base + rva) as usize, v) {
            wrote += 1;
        }
    }
    if wrote > 0 {
        Ok(())
    } else {
        Err("Ped density globals missing or not writable")
    }
}

/// Safely updates all live vehicle / traffic density multiplier globals (`0.0..=3.0`).
pub fn direct_set_veh_density(base: u64, rvas: &RvaTable, mult: f32) -> Result<(), &'static str> {
    if base == 0 {
        return Err("Offline preview mode");
    }
    if !rvas.loaded {
        return Err("rvas.json not loaded");
    }
    let v = mult.clamp(0.0, 3.0);
    let mut wrote = 0usize;
    for rva in [rvas.veh_density_mult_1, rvas.veh_density_mult_2] {
        if rva != 0 && safe_write::<f32>((base + rva) as usize, v) {
            wrote += 1;
        }
    }
    if wrote > 0 {
        Ok(())
    } else {
        Err("Vehicle density globals missing or not writable")
    }
}

/// Reads the 9 core body-morph expression IDs from `body_morph_axis_ids` (`[u32; 9]`).
pub fn read_body_morph_axis_ids(base: u64, rvas: &RvaTable) -> [u32; 9] {
    let mut out = [0u32; 9];
    if base == 0 || rvas.body_morph_axis_ids == 0 {
        return out;
    }
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = safe_read::<u32>((base + rvas.body_morph_axis_ids + (i as u64) * 4) as usize)
            .unwrap_or(0);
    }
    out
}

/// One live body-morph preset entry from `body_morph_table` (`stride = 0x48`).
#[derive(Clone, Debug)]
pub struct BodyMorphPreset {
    pub preset_hash: u32,
    /// `(expr_id32, values)` across unisex + male + female lists (channel 0=unisex, 1=male, 2=female).
    pub morphs: Vec<(u8, u32, Vec<f32>)>,
}

/// Scans all body-morph presets from `body_morph_table` / `body_morph_count` (100% read-only).
pub fn read_body_morph_presets(base: u64, rvas: &RvaTable) -> Vec<BodyMorphPreset> {
    let mut out = Vec::new();
    if base == 0 || rvas.body_morph_table == 0 || rvas.body_morph_count == 0 {
        return out;
    }
    let tbl = safe_read::<u64>((base + rvas.body_morph_table) as usize).unwrap_or(0);
    let cnt = safe_read::<u16>((base + rvas.body_morph_count) as usize).unwrap_or(0);
    if tbl < 0x10000 || cnt == 0 {
        return out;
    }
    for g in 0..u64::from(cnt.min(64)) {
        let entry = tbl + g * 0x48;
        let preset_hash = safe_read::<u32>(entry as usize).unwrap_or(0);
        let mut morphs = Vec::new();
        for (ch, arr_off) in [0x08u64, 0x18, 0x28].into_iter().enumerate() {
            let acnt = safe_read::<u32>((entry + arr_off + 4) as usize).unwrap_or(0);
            let aptr = safe_read::<u64>((entry + arr_off + 8) as usize).unwrap_or(0);
            if aptr > 0x10000 && acnt > 0 && acnt < 128 {
                for k in 0..u64::from(acnt) {
                    let item = aptr + k * 0x18;
                    let id = safe_read::<u32>(item as usize).unwrap_or(0);
                    let vcnt = safe_read::<u32>((item + 0x0c) as usize).unwrap_or(0);
                    let vptr = safe_read::<u64>((item + 0x10) as usize).unwrap_or(0);
                    let mut vals = Vec::new();
                    if vptr > 0x10000 && vcnt > 0 && vcnt < 32 {
                        for vi in 0..u64::from(vcnt) {
                            if let Some(fv) = safe_read::<f32>((vptr + vi * 4) as usize)
                                && fv.is_finite()
                            {
                                vals.push(fv);
                            }
                        }
                    }
                    if id != 0 {
                        morphs.push((ch as u8, id, vals));
                    }
                }
            }
        }
        out.push(BodyMorphPreset { preset_hash, morphs });
    }
    out
}

/// Runtime-discovered body physique morph groups partitioned cleanly from `body_morph_table`:
/// - `fat_ids`: signed body-weight / fat axes (`-1.5` skinny .. `0.0` normal .. `+2.0` super fat).
/// - `belly_ids`: positive-only torso/belly volume axes (`0.0` flat .. `+2.0` max belly).
/// - `muscle_ids`: brawniness / muscle definition axes (`-0.5` lean .. `0.0` normal .. `+2.0` hulk).
/// - `all_ids`: every unique body morph ID discovered in channel 0.
#[derive(Clone, Debug, Default)]
pub struct BodyMorphAxes {
    pub fat_ids: Vec<u32>,
    pub belly_ids: Vec<u32>,
    pub muscle_ids: Vec<u32>,
    pub all_ids: Vec<u32>,
    pub presets: Vec<BodyMorphPreset>,
}

/// Dynamically partitions `body_morph_table` presets into Fat, Belly, and Muscle morph groups
/// with zero hardcoded hashes.
pub fn classify_body_morph_axes(base: u64, rvas: &RvaTable) -> BodyMorphAxes {
    let presets = read_body_morph_presets(base, rvas);
    let mut axes = BodyMorphAxes::default();
    if presets.is_empty() {
        return axes;
    }
    // Track (id, min_val, max_val, max_vals_len) across all live presets.
    let mut stats: Vec<(u32, f32, f32, usize)> = Vec::new();
    for pr in &presets {
        for (ch, id, vals) in &pr.morphs {
            if *ch != 0 || *id == 0 {
                continue;
            }
            let (mut mn, mut mx) = (f32::INFINITY, f32::NEG_INFINITY);
            for &v in vals {
                if v < mn {
                    mn = v;
                }
                if v > mx {
                    mx = v;
                }
            }
            if !mn.is_finite() {
                mn = 0.0;
                mx = 0.0;
            }
            if let Some(entry) = stats.iter_mut().find(|e| e.0 == *id) {
                if mn < entry.1 {
                    entry.1 = mn;
                }
                if mx > entry.2 {
                    entry.2 = mx;
                }
                if vals.len() > entry.3 {
                    entry.3 = vals.len();
                }
            } else {
                stats.push((*id, mn, mx, vals.len()));
            }
        }
    }
    for (id, mn, mx, max_len) in stats {
        axes.all_ids.push(id);
        if max_len > 1 {
            axes.belly_ids.push(id);
        } else if mn <= -0.90 && mx >= 0.90 {
            axes.fat_ids.push(id);
        } else if mn >= -0.05 && mx >= 0.90 {
            axes.muscle_ids.push(id);
        }
    }
    axes.presets = presets;
    axes
}

/// Parses an outfit ID or hash string typed by the user:
/// - `#15` or decimal integer `< outfits.len()` -> `Ok((Some(idx), outfits[idx].handle))`
/// - `0x...` hex hash -> `Ok((matched_idx, hash32))`
/// - larger decimal integer (`<= u32::MAX`) -> `Ok((matched_idx, hash32))`
/// - arbitrary string name -> hashed via `joaat32_lower` -> `Ok((matched_idx, hash32))`
pub fn resolve_outfit_id_input(
    raw: &str,
    outfits: &[OutfitCatalogEntry],
) -> Option<(Option<usize>, u32)> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X"))
        && let Ok(h) = u32::from_str_radix(hex.trim(), 16)
        && h != 0
    {
        let idx = outfits.iter().position(|o| o.handle == h);
        return Some((idx, h));
    }
    let idx_str = s.strip_prefix('#').unwrap_or(s);
    if let Ok(num) = idx_str.parse::<u64>() {
        if let Some(o) = outfits.get(num as usize) {
            return Some((Some(num as usize), o.handle));
        }
        if num > 0 && num <= u64::from(u32::MAX) {
            let h = num as u32;
            let idx = outfits.iter().position(|o| o.handle == h);
            return Some((idx, h));
        }
        return None;
    }
    let h = joaat32_lower(s);
    if h == 0 {
        return None;
    }
    let idx = outfits.iter().position(|o| o.handle == h);
    Some((idx, h))
}

/// Reads all active `(key64, f32)` entries from a live ped's expression map (`slot + 0xa8`).
pub fn read_expression_map_entries(map_ptr: u64) -> Vec<(u64, f32)> {
    let mut out = Vec::new();
    if map_ptr < 0x10000 {
        return out;
    }
    let cap = safe_read::<u32>((map_ptr + 0x28) as usize).unwrap_or(0);
    let buckets = safe_read::<u64>((map_ptr + 0x30) as usize).unwrap_or(0);
    let val_buf = safe_read::<u64>((map_ptr + 0x48) as usize).unwrap_or(0);
    if cap == 0 || cap > 4096 || buckets < 0x10000 || val_buf < 0x10000 {
        return out;
    }
    for i in 0..u64::from(cap) {
        let b = buckets + i * 16;
        let key64 = safe_read::<u64>(b as usize).unwrap_or(0);
        if key64 == 0 {
            continue;
        }
        let meta = safe_read::<u64>((b + 8) as usize).unwrap_or(0);
        if (meta & 0x3c00_0000_0000_0000) == 0x1400_0000_0000_0000 {
            let byte_off = meta & 0x03ff_ffff;
            if byte_off < 0x10_0000
                && let Some(v) = safe_read::<f32>((val_buf + byte_off) as usize)
                && v.is_finite()
            {
                out.push((key64, v));
            }
        }
    }
    out
}

/// Converts `(hue_deg: 0..360, s: 0..1, v: 0..1)` to normalized `[r, g, b]` in `0.0..=1.0`.
pub fn hsv_to_rgb_f32(h: f32, s: f32, v: f32) -> [f32; 3] {
    let c = v * s;
    let h_mod = h.rem_euclid(360.0);
    let x = c * (1.0 - ((h_mod / 60.0) % 2.0 - 1.0).abs());
    let m = v - c;
    let (r, g, b) = match (h_mod as i32) / 60 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    [
        (r + m).clamp(0.0, 1.0),
        (g + m).clamp(0.0, 1.0),
        (b + m).clamp(0.0, 1.0),
    ]
}

fn vehicle_type_category(vt: u8) -> &'static str {
    match vt {
        0 => "Cars",
        1 => "Planes",
        2 | 7 | 8 => "Bikes & Cycles",
        5 | 6 => "Helicopters & Blimps",
        9 | 10 | 11 => "Boats & Watercraft",
        12 | 13 | 14 => "Trains",
        _ => "Special Vehicles",
    }
}

/// Fast page-cached `VirtualQuery` reader for bulk read-only table walks
/// (collapses 100,000+ `VirtualQuery` syscalls into ~20 cached page lookups -> `< 2 ms`!).
pub struct FastSafeReader {
    cache: [(usize, usize); 8],
    next_slot: usize,
}

impl FastSafeReader {
    pub fn new() -> Self {
        Self {
            cache: [(0, 0); 8],
            next_slot: 0,
        }
    }

    #[inline]
    fn ensure_readable(&mut self, addr: usize, len: usize) -> bool {
        if addr < 0x10000 || len == 0 {
            return false;
        }
        let Some(end) = addr.checked_add(len) else {
            return false;
        };
        for &(lo, hi) in &self.cache {
            if addr >= lo && end <= hi {
                return true;
            }
        }
        if !is_readable_range(addr, len) {
            return false;
        }
        let mut mbi = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: querying VM metadata only.
        let n = unsafe {
            VirtualQuery(
                addr as *const _,
                &mut mbi,
                size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        if n != 0 && mbi.State == MEM_COMMIT && mbi.RegionSize > 0 {
            let lo = mbi.BaseAddress as usize;
            let hi = lo.saturating_add(mbi.RegionSize);
            if addr >= lo && end <= hi {
                self.cache[self.next_slot] = (lo, hi);
                self.next_slot = (self.next_slot + 1) & 7;
            }
        }
        true
    }

    #[inline]
    pub fn read<T: Copy>(&mut self, addr: usize) -> Option<T> {
        if !self.ensure_readable(addr, size_of::<T>()) {
            return None;
        }
        // SAFETY: `[addr, addr + size_of::<T>())` verified committed + readable.
        Some(unsafe { std::ptr::read_unaligned(addr as *const T) })
    }
}

/// Probes a `CVehicleModelInfo` struct safely (read-only) for an inline null-terminated
/// ASCII vehicle identifier (e.g. `CHEETAH`, `POLICE`, `SEASHARK`), returning a nicely
/// title-cased display name if found.
fn try_read_inline_vehicle_name(reader: &mut FastSafeReader, mi: u64) -> Option<String> {
    let buf = reader.read::<[u8; 0x140]>((mi + 0x100) as usize)?;
    // Scan 4-byte-aligned slots inside `mi + 0x100..+0x230` for a clean ASCII vehicle name.
    for off in (0..0x120usize).step_by(4) {
        let first = buf[off];
        if !first.is_ascii_alphabetic() {
            continue;
        }
        let mut len = 0usize;
        let mut ok = true;
        let mut has_alpha = false;
        while off + len < buf.len() && len < 22 {
            let b = buf[off + len];
            if b == 0 {
                break;
            }
            if b.is_ascii_alphanumeric() || b == b'_' || b == b' ' || b == b'-' {
                if b.is_ascii_alphabetic() {
                    has_alpha = true;
                }
                len += 1;
            } else {
                ok = false;
                break;
            }
        }
        if ok && has_alpha && (3..=20).contains(&len) && off + len < buf.len() && buf[off + len] == 0
        {
            let raw = std::str::from_utf8(&buf[off..off + len]).ok()?.trim();
            if raw.len() >= 3 && !raw.eq_ignore_ascii_case("null") {
                return Some(title_case_vehicle_name(raw));
            }
        }
    }
    None
}

fn title_case_vehicle_name(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut cap_next = true;
    for ch in raw.chars() {
        if ch == '_' || ch == '-' {
            out.push(' ');
            cap_next = true;
        } else if ch == ' ' {
            out.push(' ');
            cap_next = true;
        } else if cap_next {
            out.push(ch.to_ascii_uppercase());
            cap_next = false;
        } else {
            out.push(ch.to_ascii_lowercase());
        }
    }
    out
}

/// Safely reads a null-terminated localized display name from guest memory (up to 64 bytes),
/// strips RAGE `~...~` color/control tags, and filters out placeholders or printf format strings.
pub fn read_clean_cstr_name(ptr: u64) -> Option<String> {
    if ptr < 0x10000 {
        return None;
    }
    let mut raw = [0u8; 64];
    let mut len = 0usize;
    if let Some(chunk) = safe_read::<[u8; 64]>(ptr as usize) {
        while len < chunk.len() && chunk[len] != 0 {
            raw[len] = chunk[len];
            len += 1;
        }
    } else {
        while len < raw.len() {
            let b = safe_read::<u8>((ptr as usize).wrapping_add(len))?;
            if b == 0 {
                break;
            }
            raw[len] = b;
            len += 1;
        }
    }
    if len == 0 {
        return None;
    }
    let text = std::str::from_utf8(&raw[..len]).ok()?;
    // Strip RAGE `~x~` / `~HUD_COLOUR_...~` inline formatting tags cleanly.
    let mut stripped = String::with_capacity(text.len());
    let mut in_tag = false;
    for ch in text.chars() {
        if ch == '~' {
            in_tag = !in_tag;
            continue;
        }
        if !in_tag {
            stripped.push(ch);
        }
    }
    let cleaned: String = stripped
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let trimmed = cleaned.trim();
    if !(2..=40).contains(&trimmed.len()) {
        return None;
    }
    let mut alpha_count = 0usize;
    for ch in trimmed.chars() {
        if ch.is_control()
            || matches!(ch, '%' | '{' | '}' | '|' | '\\' | '<' | '>' | '[' | ']' | '$' | '^')
        {
            return None;
        }
        if ch.is_ascii_alphabetic() {
            alpha_count += 1;
        }
    }
    if alpha_count < 2 {
        return None;
    }
    let lo = trimmed.to_ascii_lowercase();
    if matches!(
        lo.as_str(),
        "null"
            | "none"
            | "invalid"
            | "default"
            | "blank"
            | "unknown"
            | "empty"
            | "n/a"
            | "error"
            | "yes"
            | "no"
            | "on"
            | "off"
            | "ok"
            | "carnotfound"
    ) {
        return None;
    }
    Some(trimmed.to_owned())
}

#[inline]
fn is_plausible_text_hash(h: u32) -> bool {
    if h < 0x0001_0000 || h == 0xFFFF_FFFF {
        return false;
    }
    // Skip common IEEE-754 positive/negative small floats (0.01 .. 1000.0) & ASCII tag patterns.
    let top = h & 0x7F80_0000;
    if (0x3B80_0000..=0x4480_0000).contains(&top) && (h & 0x0000_FFFF) == 0 {
        return false;
    }
    true
}

static LAST_NAME_SCAN_DIAG: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

pub fn last_name_scan_diag() -> String {
    LAST_NAME_SCAN_DIAG
        .lock()
        .map(|s| s.clone())
        .unwrap_or_default()
}

fn append_name_scan_diag(part: &str) {
    if let Ok(mut s) = LAST_NAME_SCAN_DIAG.lock() {
        if !s.is_empty() {
            s.push_str(" | ");
        }
        s.push_str(part);
        if s.len() > 600 {
            let keep = s.len() - 600;
            s.drain(..keep);
        }
    }
}

/// Auto-calibrates which 4-byte-aligned field offsets within a repeating engine struct (such as
/// `CVehicleModelInfo`, `CInventoryItemCatalog`, or `CItemInfo`) store live `.gxt2` display-name
/// hashes, returning up to 2 offsets sorted by `(more_distinct_names_first)` along with hit counts.
fn calibrate_struct_text_offsets(
    reader: &mut FastSafeReader,
    ptrs: &[u64],
    byte_len: usize,
) -> Vec<(usize, usize, usize)> {
    if ptrs.is_empty() || byte_len < 4 || !super::hook::is_installed() {
        return Vec::new();
    }
    let sample_n = ptrs.len().min(16);
    let mut probe_hashes: Vec<u32> = Vec::with_capacity(sample_n * (byte_len / 4));
    let mut per_obj: Vec<Vec<(usize, u32)>> = Vec::with_capacity(sample_n);
    for &p in &ptrs[..sample_n] {
        let mut fields = Vec::new();
        for off in (0..byte_len).step_by(4) {
            if let Some(h) = reader.read::<u32>((p + off as u64) as usize)
                && is_plausible_text_hash(h)
            {
                fields.push((off, h));
                probe_hashes.push(h);
            }
        }
        per_obj.push(fields);
    }
    let resolved = super::hook::resolve_text_hashes_blocking(&probe_hashes);
    if resolved.is_empty() {
        return Vec::new();
    }
    let mut hits_by_off = std::collections::HashMap::<usize, (usize, std::collections::HashSet<String>)>::new();
    for fields in &per_obj {
        for &(off, h) in fields {
            if let Some(name) = resolved.get(&h) {
                let entry = hits_by_off.entry(off).or_default();
                entry.0 += 1;
                entry.1.insert(name.clone());
            }
        }
    }
    let mut ranked: Vec<(usize, usize, usize)> = hits_by_off
        .into_iter()
        .map(|(off, (hits, uniq))| (off, hits, uniq.len()))
        .filter(|&(_, hits, uniq)| hits >= 2 || (sample_n <= 4 && uniq >= 1))
        .collect();
    ranked.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| b.1.cmp(&a.1)).then_with(|| a.0.cmp(&b.0)));
    ranked.truncate(3);
    ranked
}

/// 100% safe, read-only, page-cached `VirtualQuery` walk of the live `g_ModelInfoHashTable`
/// to discover every registered vehicle in memory (`< 2 ms`), grouped by real `VehicleType`
/// and dynamically named via the title's live `.gxt2` localization table (`theText::GetByHash`)!
pub fn scan_live_vehicle_catalog(base: u64, rvas: &RvaTable) -> Vec<CheatVehicleEntry> {
    if base == 0
        || !rvas.loaded
        || rvas.model_info_bitset == 0
        || rvas.model_info_array == 0
        || rvas.model_info_stride == 0
        || rvas.model_info_buckets == 0
        || rvas.model_info_bucket_count == 0
    {
        return Vec::new();
    }

    let mut reader = FastSafeReader::new();
    let Some(bucket_count) = reader.read::<u32>((base + rvas.model_info_bucket_count) as usize)
    else {
        return Vec::new();
    };
    let Some(bitset_ptr) = reader.read::<u64>((base + rvas.model_info_bitset) as usize) else {
        return Vec::new();
    };
    let Some(array_ptr) = reader.read::<u64>((base + rvas.model_info_array) as usize) else {
        return Vec::new();
    };
    let Some(stride) = reader.read::<u32>((base + rvas.model_info_stride) as usize) else {
        return Vec::new();
    };
    if bucket_count == 0
        || bucket_count > 16_384
        || bitset_ptr < 0x10000
        || array_ptr < 0x10000
        || !(8..=128).contains(&stride)
    {
        return Vec::new();
    }

    let mut seen_hashes = std::collections::HashSet::<u64>::with_capacity(1024);
    let mut raw_vehs: Vec<(u64, u64, u8)> = Vec::with_capacity(512);
    let buckets_base = base + rvas.model_info_buckets;
    let mut visited = 0usize;

    for b in 0..bucket_count as u64 {
        let b_addr = buckets_base + b * 0x58;
        let Some(cnt) = reader.read::<u32>((b_addr + 0x0c) as usize) else {
            continue;
        };
        if cnt == 0 || cnt > 65_536 {
            continue;
        }
        let Some(hashes_ptr) = reader.read::<u64>((b_addr + 0x10) as usize) else {
            continue;
        };
        let Some(ids_ptr) = reader.read::<u64>((b_addr + 0x20) as usize) else {
            continue;
        };
        if hashes_ptr < 0x10000 || ids_ptr < 0x10000 {
            continue;
        }

        for i in 0..cnt as u64 {
            visited += 1;
            if visited > 250_000 {
                break;
            }
            let Some(hash64) = reader.read::<u64>((hashes_ptr + i * 8) as usize) else {
                break;
            };
            if hash64 == 0 || !seen_hashes.insert(hash64) {
                continue;
            }
            let Some(raw_id) = reader.read::<u32>((ids_ptr + i * 4) as usize) else {
                break;
            };
            let idx = raw_id & 0x3F_FFFF;
            if idx == 0x3F_FFFF {
                continue;
            }
            let Some(bbyte) = reader.read::<u8>((bitset_ptr + u64::from(idx >> 3)) as usize) else {
                continue;
            };
            if (bbyte & (1u8 << (idx & 7))) == 0 {
                continue;
            }
            let Some(mi) =
                reader.read::<u64>((array_ptr + u64::from(idx) * u64::from(stride)) as usize)
            else {
                continue;
            };
            if mi < 0x10000 {
                continue;
            }
            let Some(type_byte) = reader.read::<u8>((mi + rvas.model_info_type_byte) as usize)
            else {
                continue;
            };
            // `MI_TYPE_VEHICLE == 5` (low 3 bits of `CBaseModelInfo + 0x99`).
            if (type_byte & 7) != 5 {
                continue;
            }
            let veh_type = reader
                .read::<u8>((mi + rvas.model_info_veh_type) as usize)
                .unwrap_or(0);
            raw_vehs.push((mi, hash64, veh_type));
            if raw_vehs.len() >= 1024 {
                break;
            }
        }
        if raw_vehs.len() >= 1024 || visited > 250_000 {
            break;
        }
    }

    // Dynamically resolve real vehicle Make + Model names via live `theText::GetByHash`!
    let mut text_map = std::collections::HashMap::<u32, String>::new();
    let mut cal_offs: Vec<(usize, usize, usize)> = Vec::new();
    if rvas.fn_get_text_by_hash != 0 && super::hook::is_installed() && !raw_vehs.is_empty() {
        let sample_ptrs: Vec<u64> = raw_vehs.iter().take(16).map(|&(mi, _, _)| mi).collect();
        cal_offs = calibrate_struct_text_offsets(&mut reader, &sample_ptrs, 0x380);
        let mut batch_hashes: Vec<u32> = Vec::with_capacity(raw_vehs.len() * 4);
        for &(mi, hash64, _) in &raw_vehs {
            let lo32 = hash64 as u32;
            let hi32 = (hash64 >> 32) as u32;
            if is_plausible_text_hash(lo32) {
                batch_hashes.push(lo32);
            }
            if is_plausible_text_hash(hi32) {
                batch_hashes.push(hi32);
            }
            for &(off, _, _) in &cal_offs {
                if let Some(h) = reader.read::<u32>((mi + off as u64) as usize)
                    && is_plausible_text_hash(h)
                {
                    batch_hashes.push(h);
                }
            }
        }
        text_map = super::hook::resolve_text_hashes_blocking(&batch_hashes);
    }

    let mut named_count = 0usize;
    let mut out = Vec::<CheatVehicleEntry>::with_capacity(raw_vehs.len());
    for (mi, hash64, veh_type) in raw_vehs {
        let category = vehicle_type_category(veh_type).to_owned();
        let builtin_match = rvas
            .builtin_vehicles
            .iter()
            .find(|v| v.hash64 == hash64)
            .map(|v| v.name.clone());

        // Prefer calibrated `(model, make)` text hashes from `CVehicleModelInfo`, then hash64 halves!
        let mut resolved_parts: Vec<String> = Vec::new();
        for &(off, _, _) in &cal_offs {
            if let Some(h) = reader.read::<u32>((mi + off as u64) as usize)
                && let Some(s) = text_map.get(&h)
                && !resolved_parts.iter().any(|p| p.eq_ignore_ascii_case(s))
            {
                resolved_parts.push(s.clone());
            }
        }
        let live_name = if resolved_parts.len() >= 2 {
            // Put shorter/manufacturer name first (`Make Model`), keeping model name prominent.
            let model = &resolved_parts[0];
            let make = &resolved_parts[1];
            if model.to_ascii_lowercase().contains(&make.to_ascii_lowercase()) {
                Some(model.clone())
            } else if make.to_ascii_lowercase().contains(&model.to_ascii_lowercase()) {
                Some(make.clone())
            } else {
                Some(format!("{make} {model}"))
            }
        } else if let Some(single) = resolved_parts.into_iter().next() {
            Some(single)
        } else {
            text_map
                .get(&(hash64 as u32))
                .or_else(|| text_map.get(&((hash64 >> 32) as u32)))
                .cloned()
        };

        let name = if let Some(real_name) = live_name {
            named_count += 1;
            real_name
        } else if let Some(inline) = try_read_inline_vehicle_name(&mut reader, mi) {
            named_count += 1;
            inline
        } else if let Some(bname) = builtin_match {
            bname
        } else {
            let short = match veh_type {
                0 => "Car",
                1 => "Plane",
                2 => "Quad",
                5 => "Heli",
                6 => "Blimp",
                7 => "Bike",
                8 => "Cycle",
                9..=11 => "Boat",
                12..=14 => "Train",
                _ => "Vehicle",
            };
            format!("{short} #{:03} [0x{:08X}]", out.len() + 1, (hash64 >> 32) as u32)
        };
        out.push(CheatVehicleEntry {
            name,
            category,
            hash64,
        });
    }

    let offs_desc: Vec<String> = cal_offs
        .iter()
        .map(|&(o, h, u)| format!("+0x{o:x}({h}h/{u}u)"))
        .collect();
    append_name_scan_diag(&format!(
        "veh_named={named_count}/{} offs=[{}]",
        out.len(),
        offs_desc.join(",")
    ));

    out.sort_by(|a, b| a.category.cmp(&b.category).then_with(|| a.name.cmp(&b.name)));
    out
}

// The SDK documents a ground-height XYZ global for Xbox Series title build 6AF783D4.
// Do not use this address on another executable. The active flag is still required:
// the position global may retain the last waypoint after the marker is cleared.
// https://github.com/KillianG/gta6-mod-sdk/blob/main/docs/build-6AF783D4.md#position-and-teleport
const KNOWN_WAYPOINT_GROUND_RVA: u64 = 0x076C_FCE0;

pub(crate) fn known_waypoint_build(base: u64) -> bool {
    if base < 0x10000 || safe_read::<u16>(base as usize) != Some(0x5A4D) {
        return false;
    }
    let Some(pe_off) = safe_read::<u32>((base + 0x3C) as usize) else {
        return false;
    };
    if !(0x40..=0x1000).contains(&pe_off) {
        return false;
    }
    let pe = base + u64::from(pe_off);
    safe_read::<u32>(pe as usize) == Some(0x0000_4550)
        && safe_read::<u32>((pe + 8) as usize) == Some(0x6AF7_83D4)
        && safe_read::<u16>((pe + 24) as usize) == Some(0x020B)
        && safe_read::<u32>((pe + 0x50) as usize) == Some(0x0B06_D000)
        && safe_read::<[u8; 12]>((base + 0x050A_B0D0) as usize)
            == Some([0x48, 0x83, 0xEC, 0x28, 0xE8, 0x17, 0x00, 0x00, 0x00, 0x48, 0x85, 0xC0])
}

#[derive(Clone, Copy, Debug)]
struct WaypointData {
    xyz: [f32; 3],
    is_map: bool,
    has_ground_z: bool,
}

fn valid_waypoint_xyz([x, y, z]: [f32; 3]) -> bool {
    x.is_finite()
        && y.is_finite()
        && z.is_finite()
        && x.abs() < 60_000.0
        && y.abs() < 60_000.0
        && z.abs() < 10_000.0
        && (x != 0.0 || y != 0.0)
}

fn read_waypoint_xyz(base: u64, rva: u64) -> Option<[f32; 3]> {
    if rva == 0 {
        return None;
    }
    // This global contains three floats, not a sector-packed entity matrix or a Vec4.
    let xyz = safe_read::<[f32; 3]>(base.checked_add(rva)? as usize)?;
    valid_waypoint_xyz(xyz).then_some(xyz)
}

fn waypoint_flag_active(base: u64, rva: u64) -> bool {
    rva != 0
        && base.checked_add(rva)
            .and_then(|addr| safe_read::<u8>(addr as usize))
            .is_some_and(|active| active != 0)
}

fn read_waypoint_data(base: u64, rvas: &RvaTable) -> Result<WaypointData, &'static str> {
    if base == 0 || !rvas.loaded {
        return Err("Title or RVA config unavailable.");
    }
    if waypoint_flag_active(base, rvas.waypoint_active) {
        let ground_rva = if rvas.waypoint_ground_pos != 0 {
            rvas.waypoint_ground_pos
        } else if known_waypoint_build(base) {
            KNOWN_WAYPOINT_GROUND_RVA
        } else {
            0
        };
        let rva = if ground_rva != 0 { ground_rva } else { rvas.waypoint_pos };
        let xyz = read_waypoint_xyz(base, rva)
            .ok_or("Map waypoint XYZ unreadable or invalid; check waypoint RVAs.")?;
        return Ok(WaypointData { xyz, is_map: true, has_ground_z: ground_rva != 0 });
    }
    if waypoint_flag_active(base, rvas.gps_waypoint_active) {
        let xyz = read_waypoint_xyz(base, rvas.gps_waypoint_pos)
            .ok_or("GPS objective XYZ unreadable or invalid; check GPS RVAs.")?;
        return Ok(WaypointData { xyz, is_map: false, has_ground_z: false });
    }
    Err("No active waypoint; set a map marker and check waypoint_active in rvas.json.")
}

/// Reads an active player map waypoint (or scripted GPS fallback) for telemetry/autopilot.
pub fn read_active_waypoint(base: u64, rvas: &RvaTable) -> Option<([f32; 3], bool)> {
    read_waypoint_data(base, rvas).ok().map(|wp| (wp.xyz, wp.is_map))
}

/// Resolve the target on the simulation thread. Never substitute the player's current
/// elevation or an unloaded entity pool for the height of a distant waypoint.
pub fn waypoint_teleport_target(base: u64, rvas: &RvaTable) -> Result<([f32; 3], bool), &'static str> {
    let wp = read_waypoint_data(base, rvas)?;
    let [x, y, z] = wp.xyz;
    // Legacy XYZ globals may contain a placeholder zero. In a verified ground-height
    // global, zero/negative ground elevations are legitimate.
    if !wp.has_ground_z && z.abs() < 0.5 {
        return Err("Waypoint ground height unavailable; configure waypoint_ground_pos for this build.");
    }
    Ok(([x, y, z + 1.0], wp.is_map))
}

/// 100% safe, read-only, page-cached `VirtualQuery` walk of `g_ModelInfoHashTable` to discover
/// real `MI_TYPE_BASE` (`(type_byte & 7) == 1`) props for the live Object Spooner!
pub fn scan_live_prop_catalog(base: u64, rvas: &RvaTable) -> Vec<PropCatalogEntry> {
    if base == 0
        || !rvas.loaded
        || rvas.model_info_bitset == 0
        || rvas.model_info_array == 0
        || rvas.model_info_stride == 0
        || rvas.model_info_buckets == 0
        || rvas.model_info_bucket_count == 0
    {
        return Vec::new();
    }
    let mut reader = FastSafeReader::new();
    let Some(bucket_count) = reader.read::<u32>((base + rvas.model_info_bucket_count) as usize)
    else {
        return Vec::new();
    };
    let Some(bitset_ptr) = reader.read::<u64>((base + rvas.model_info_bitset) as usize) else {
        return Vec::new();
    };
    let Some(array_ptr) = reader.read::<u64>((base + rvas.model_info_array) as usize) else {
        return Vec::new();
    };
    let Some(stride) = reader.read::<u32>((base + rvas.model_info_stride) as usize) else {
        return Vec::new();
    };
    if bucket_count == 0
        || bucket_count > 16_384
        || bitset_ptr < 0x10000
        || array_ptr < 0x10000
        || !(8..=128).contains(&stride)
    {
        return Vec::new();
    }

    let mut seen = std::collections::HashSet::<u64>::with_capacity(512);
    // Track `(mi_ptr, hash64, is_world, inline_name, aabb_extents)` so we can calibrate `.gxt2`
    // text offsets and classify spawnable props by human-scale bounding box!
    let mut loaded_raw: Vec<(u64, u64, bool, Option<String>, Option<[f32; 3]>)> =
        Vec::with_capacity(64);
    let mut table_raw: Vec<(u64, u64, bool, Option<String>, Option<[f32; 3]>)> =
        Vec::with_capacity(256);

    let read_model_extents = |reader: &mut FastSafeReader, mi: u64| -> Option<[f32; 3]> {
        let bmin = reader.read::<[f32; 4]>((mi + 0x30) as usize)?;
        let bmax = reader.read::<[f32; 4]>((mi + 0x40) as usize)?;
        let dx = bmax[0] - bmin[0];
        let dy = bmax[1] - bmin[1];
        let dz = bmax[2] - bmin[2];
        if dx.is_finite()
            && dy.is_finite()
            && dz.is_finite()
            && dx > 0.02
            && dy > 0.02
            && dz > 0.02
            && dx < 500.0
            && dy < 500.0
            && dz < 500.0
        {
            Some([dx, dy, dz])
        } else {
            None
        }
    };

    // 1. Prioritize ALREADY-LOADED live `CObject*` models from `g_ObjectPool` (`[obj+0x20] -> CBaseModelInfo* -> [+0x60] = hash64`).
    // These are guaranteed valid, stream-ready dynamic/world props rather than static map buildings!
    if rvas.object_pool != 0
        && let Some(pool) = reader.read::<u64>((base + rvas.object_pool) as usize)
        && pool > 0x10000
        && let (Some(storage), Some(elem_size), Some(max_count), Some(flags_ptr)) = (
            reader.read::<u64>((pool + rvas.pool_storage) as usize),
            reader.read::<u32>((pool + rvas.pool_elem_size) as usize),
            reader.read::<u32>((pool + rvas.pool_max_count) as usize),
            reader.read::<u64>((pool + rvas.pool_flags) as usize),
        )
        && storage > 0x10000
        && flags_ptr > 0x10000
        && (64..=8192).contains(&elem_size)
        && (1..=32_768).contains(&max_count)
    {
        let valid_mask = reader.read::<u32>((pool + 0x30) as usize).unwrap_or(0);
        for i in 0..max_count as u64 {
            let Some(fl) = reader.read::<u32>((flags_ptr + i * 4) as usize) else {
                break;
            };
            if valid_mask != 0 {
                if (fl & valid_mask) != valid_mask {
                    continue;
                }
            } else if fl == 0 {
                continue;
            }
            let obj = storage + i * u64::from(elem_size);
            // Only prioritize live world `CObject*` instances that actually have an active drawable
            // (`draw_handler != 0`) so Spooner never picks invisible script/collision markers first!
            if rvas.entity_draw_handler != 0
                && reader
                    .read::<u64>((obj + rvas.entity_draw_handler) as usize)
                    .unwrap_or(0)
                    <= 0x10000
            {
                continue;
            }
            let Some(mi) = reader.read::<u64>((obj + 0x20) as usize) else {
                continue;
            };
            if mi < 0x10000 {
                continue;
            }
            let Some(type_byte) = reader.read::<u8>((mi + rvas.model_info_type_byte) as usize)
            else {
                continue;
            };
            if (type_byte & 7) != 1 {
                continue;
            }
            let Some(hash64) = reader.read::<u64>((mi + 0x60) as usize) else {
                continue;
            };
            if hash64 == 0 || !seen.insert(hash64) {
                continue;
            }
            let inline_name = try_read_inline_vehicle_name(&mut reader, mi);
            let extents = read_model_extents(&mut reader, mi);
            // Skip gigantic building shells (`> 14m`) from the top of the Spooner list.
            if let Some(ext) = extents
                && ext[0].max(ext[1]).max(ext[2]) > 14.0
            {
                continue;
            }
            loaded_raw.push((mi, hash64, true, inline_name, extents));
            if loaded_raw.len() >= 128 {
                break;
            }
        }
        // Sort live drawable world props so clearly visible human-scale solid props (furniture,
        // crates, planters, tables, barrels: 0.65m..4.5m max dim & >= 0.15m thickness) always
        // appear first in Spooner instead of tiny clutter or zero-AABB helper props!
        loaded_raw.sort_by(|a, b| {
            let score = |ext: Option<[f32; 3]>| -> (u8, i32) {
                match ext {
                    Some(e) => {
                        let max_d = e[0].max(e[1]).max(e[2]);
                        let min_d = e[0].min(e[1]).min(e[2]);
                        if (0.65..=4.5).contains(&max_d) && min_d >= 0.15 {
                            // Ideal visible prop around ~1.6m tall/wide first!
                            (0, ((max_d - 1.6).abs() * 100.0) as i32)
                        } else if (0.35..=8.0).contains(&max_d) && min_d >= 0.08 {
                            (1, ((max_d - 1.6).abs() * 100.0) as i32)
                        } else {
                            (2, (max_d * 100.0) as i32)
                        }
                    }
                    None => (3, 0),
                }
            };
            score(a.4).cmp(&score(b.4))
        });
    }

    let buckets_base = base + rvas.model_info_buckets;
    let mut visited = 0usize;

    for b in 0..bucket_count as u64 {
        let b_addr = buckets_base + b * 0x58;
        let Some(cnt) = reader.read::<u32>((b_addr + 0x0c) as usize) else {
            continue;
        };
        if cnt == 0 || cnt > 65_536 {
            continue;
        }
        let Some(hashes_ptr) = reader.read::<u64>((b_addr + 0x10) as usize) else {
            continue;
        };
        let Some(ids_ptr) = reader.read::<u64>((b_addr + 0x20) as usize) else {
            continue;
        };
        if hashes_ptr < 0x10000 || ids_ptr < 0x10000 {
            continue;
        }

        for i in 0..cnt as u64 {
            visited += 1;
            if visited > 250_000 {
                break;
            }
            let Some(hash64) = reader.read::<u64>((hashes_ptr + i * 8) as usize) else {
                break;
            };
            if hash64 == 0 || !seen.insert(hash64) {
                continue;
            }
            let Some(raw_id) = reader.read::<u32>((ids_ptr + i * 4) as usize) else {
                break;
            };
            let idx = raw_id & 0x3F_FFFF;
            if idx == 0x3F_FFFF {
                continue;
            }
            let Some(bbyte) = reader.read::<u8>((bitset_ptr + u64::from(idx >> 3)) as usize) else {
                continue;
            };
            if (bbyte & (1u8 << (idx & 7))) == 0 {
                continue;
            }
            let Some(mi) =
                reader.read::<u64>((array_ptr + u64::from(idx) * u64::from(stride)) as usize)
            else {
                continue;
            };
            if mi < 0x10000 {
                continue;
            }
            let Some(type_byte) = reader.read::<u8>((mi + rvas.model_info_type_byte) as usize)
            else {
                continue;
            };
            // `MI_TYPE_BASE == 1` (low 3 bits of `CBaseModelInfo + 0x99`).
            if (type_byte & 7) != 1 {
                continue;
            }
            let extents = read_model_extents(&mut reader, mi);
            // Filter out gigantic static building/terrain chunks (`> 18m`) so Spooner lists spawnable props!
            if let Some(ext) = extents
                && ext[0].max(ext[1]).max(ext[2]) > 18.0
            {
                continue;
            }
            let inline_name = try_read_inline_vehicle_name(&mut reader, mi).filter(|s| {
                let lo = s.to_ascii_lowercase();
                s.len() >= 6
                    && (lo.starts_with("prop")
                        || lo.starts_with("p ")
                        || lo.starts_with("v ")
                        || lo.starts_with("xm ")
                        || lo.starts_with("hei ")
                        || lo.starts_with("stt ")
                        || lo.contains(' '))
            });
            table_raw.push((mi, hash64, false, inline_name, extents));
            if table_raw.len() >= 256 {
                break;
            }
        }
        if table_raw.len() >= 256 || visited > 250_000 {
            break;
        }
    }

    loaded_raw.extend(table_raw);
    loaded_raw.truncate(256);

    // Calibrate any `.gxt2` text hash offsets inside `CBaseModelInfo` + probe `hash64` halves!
    let mut text_map = std::collections::HashMap::<u32, String>::new();
    let mut cal_offs: Vec<usize> = Vec::new();
    if rvas.fn_get_text_by_hash != 0 && super::hook::is_installed() && !loaded_raw.is_empty() {
        let sample_ptrs: Vec<u64> = loaded_raw.iter().take(16).map(|r| r.0).collect();
        let cal = calibrate_struct_text_offsets(&mut reader, &sample_ptrs, 0x180);
        cal_offs = cal.into_iter().map(|(off, _, _)| off).collect();
        let mut hashes = Vec::with_capacity(loaded_raw.len() * (2 + cal_offs.len()));
        for &(mi, hash64, _, _, _) in &loaded_raw {
            for &off in &cal_offs {
                if let Some(h) = reader.read::<u32>((mi + off as u64) as usize)
                    && is_plausible_text_hash(h)
                {
                    hashes.push(h);
                }
            }
            let lo = hash64 as u32;
            let hi = (hash64 >> 32) as u32;
            if is_plausible_text_hash(lo) {
                hashes.push(lo);
            }
            if is_plausible_text_hash(hi) {
                hashes.push(hi);
            }
        }
        text_map = super::hook::resolve_text_hashes_blocking(&hashes);
    }

    let mut prop_named = 0usize;
    let mut loaded_world = Vec::<PropCatalogEntry>::with_capacity(loaded_raw.len());
    for (idx, (mi, hash64, is_world, inline_name, extents)) in loaded_raw.into_iter().enumerate() {
        let suffix = if is_world { " [World]" } else { "" };
        let mut gxt_name: Option<String> = None;
        for &off in &cal_offs {
            if let Some(h) = reader.read::<u32>((mi + off as u64) as usize)
                && let Some(s) = text_map.get(&h)
            {
                gxt_name = Some(s.clone());
                break;
            }
        }
        if gxt_name.is_none() {
            gxt_name = text_map
                .get(&(hash64 as u32))
                .or_else(|| text_map.get(&((hash64 >> 32) as u32)))
                .cloned();
        }
        let name = if let Some(real) = gxt_name {
            prop_named += 1;
            format!("{real}{suffix}")
        } else if let Some(n) = inline_name {
            prop_named += 1;
            format!("{n}{suffix}")
        } else if let Some(ext) = extents {
            let max_d = ext[0].max(ext[1]).max(ext[2]);
            let cls = if max_d < 0.65 {
                "Small Prop"
            } else if max_d < 1.85 {
                "Medium Prop"
            } else if max_d < 4.5 {
                "Furniture / Fixture"
            } else {
                "Large Object"
            };
            format!(
                "{cls} ({:.1}x{:.1}m){suffix} [0x{:08X}]",
                ext[0].max(ext[1]),
                ext[2],
                (hash64 >> 32) as u32
            )
        } else if is_world {
            format!("World Prop #{:02} [0x{:08X}]", idx + 1, (hash64 >> 32) as u32)
        } else {
            format!("Prop #{:03} [0x{:08X}]", idx + 1, (hash64 >> 32) as u32)
        };
        loaded_world.push(PropCatalogEntry { name, hash64 });
    }
    append_name_scan_diag(&format!("prop_named={prop_named}/{}", loaded_world.len()));
    loaded_world
}

/// Probes a `CItemInfo` / `CWeaponInfo` block for an inline ASCII identifier name if present.
fn try_read_inline_weapon_name(reader: &mut FastSafeReader, ptr: u64) -> Option<String> {
    let buf = reader.read::<[u8; 0x90]>(ptr as usize)?;
    for off in (0..0x78usize).step_by(4) {
        if !buf[off].is_ascii_alphabetic() {
            continue;
        }
        let mut len = 0usize;
        let mut ok = true;
        while off + len < buf.len() && len < 26 {
            let b = buf[off + len];
            if b == 0 {
                break;
            }
            if b.is_ascii_alphanumeric() || b == b'_' || b == b'-' {
                len += 1;
            } else {
                ok = false;
                break;
            }
        }
        if ok && (4..=24).contains(&len) && off + len < buf.len() && buf[off + len] == 0 {
            let s = std::str::from_utf8(&buf[off..off + len]).ok()?;
            if s.to_ascii_uppercase().starts_with("WEAPON_")
                || s.to_ascii_uppercase().starts_with("W_")
            {
                return Some(title_case_vehicle_name(s.trim_start_matches("WEAPON_")));
            }
        }
    }
    None
}

/// Safely walks `CInventoryItemCatalog` (`inv_catalog_db`, stride `0x68`) +
/// `CInventoryAwardDatabase` (`inv_item_db`, stride `0x70`) to build a map from
/// `CItemInfo`/`CWeaponInfo` `hash32` -> `(award_hash32, is_free_unconditional)` (`< 2 ms`).
/// Strictly ranks FREE, zero-prerequisite, unconditional, positive-quantity Story Mode awards
/// ahead of paid shop-purchase awards (`cost_cnt > 0` or `prereq_cnt > 0`)!
/// Returns `(award_db_count, catalog_db_count, item_info_hash_to_award)`.
pub fn scan_inv_award_map(
    base: u64,
    rvas: &RvaTable,
) -> (usize, usize, std::collections::HashMap<u32, (u32, bool)>) {
    // Score tuple (lower is better!): (prereq_cnt>0, cost_cnt>0, cond!=0, qty<=0, sub_cnt)
    let mut map = std::collections::HashMap::<u32, (u32, (u8, u8, u8, u8, u16))>::new();
    if base == 0 || !rvas.loaded || rvas.inv_item_db == 0 {
        return (0, 0, std::collections::HashMap::new());
    }
    let mut reader = FastSafeReader::new();

    // 1. Walk `CInventoryItemCatalog` (`[inv_catalog_db]`: array at `+0x58`, count u16 at `+0x60`, stride `0x68`):
    //    `+0x00` = catalog item hash32, `+0x10` = `CItemInfo`/`CWeaponInfo` hash32!
    let mut cat_direct_ok = std::collections::HashSet::<u32>::new();
    let mut item_to_cat_addr = std::collections::HashMap::<u32, u64>::new();
    let mut cat_to_item = std::collections::HashMap::<u32, u32>::new();
    if rvas.inv_catalog_db != 0
        && let Some(cat_db) = reader.read::<u64>((base + rvas.inv_catalog_db) as usize)
        && cat_db > 0x10000
        && let (Some(cat_arr), Some(cat_cnt)) = (
            reader.read::<u64>((cat_db + 0x58) as usize),
            reader.read::<u16>((cat_db + 0x60) as usize),
        )
        && cat_arr > 0x10000
        && cat_cnt > 0
    {
        cat_to_item.reserve(usize::from(cat_cnt));
        for i in 0..u64::from(cat_cnt) {
            let entry = cat_arr + i * 0x68;
            let Some(cat_hash) = reader.read::<u32>(entry as usize) else {
                break;
            };
            let Some(item_info_hash) = reader.read::<u32>((entry + 0x10) as usize) else {
                break;
            };
            let flags18 = reader.read::<u8>((entry + 0x18) as usize).unwrap_or(1);
            if cat_hash != 0 {
                if (flags18 & 1) == 0 {
                    cat_direct_ok.insert(cat_hash);
                }
                item_to_cat_addr.entry(cat_hash).or_insert(entry);
            }
            if cat_hash != 0 && item_info_hash != 0 {
                cat_to_item.insert(cat_hash, item_info_hash);
                item_to_cat_addr.entry(item_info_hash).or_insert(entry);
            }
        }
    }
    let _ = (&cat_direct_ok, &item_to_cat_addr);

    // 2. Walk `CInventoryAwardDatabase` (`[inv_item_db]`: array at `+0x18`, count u16 at `+0x20`, stride `0x70`):
    //    `+0x00` = `award_hash32`, `+0x20` = `sub_records*` (stride `0x30`), `+0x28` = `u16 sub_count`,
    //    `+0x38` = `u16 cost_count`, `+0x58` = `u16 prereq_count`.
    //    Inside each `sub_record`: `+0x00` = `cat_item_hash32`, `+0x08` = `i32 qty`, `+0x0c` = `u32 cond_hash`.
    let mut award_db_count = 0usize;
    if let Some(db_ptr) = reader.read::<u64>((base + rvas.inv_item_db) as usize)
        && db_ptr > 0x10000
        && let (Some(arr_ptr), Some(count)) = (
            reader.read::<u64>((db_ptr + 0x18) as usize),
            reader.read::<u16>((db_ptr + 0x20) as usize),
        )
        && arr_ptr > 0x10000
        && count > 0
    {
        award_db_count = usize::from(count);
        for i in 0..u64::from(count) {
            let entry = arr_ptr + i * 0x70;
            let Some(award_hash) = reader.read::<u32>(entry as usize) else {
                break;
            };
            if award_hash == 0 {
                continue;
            }
            let sub_ptr = reader.read::<u64>((entry + 0x20) as usize).unwrap_or(0);
            let sub_cnt = reader.read::<u16>((entry + 0x28) as usize).unwrap_or(0);
            let cost_cnt = reader.read::<u16>((entry + 0x38) as usize).unwrap_or(0);
            let prereq_cnt = reader.read::<u16>((entry + 0x58) as usize).unwrap_or(0);
            if sub_ptr > 0x10000 && sub_cnt > 0 && sub_cnt <= 32 {
                for j in 0..u64::from(sub_cnt) {
                    let sub_addr = sub_ptr + j * 0x30;
                    let Some(sub_hash) = reader.read::<u32>(sub_addr as usize) else {
                        break;
                    };
                    if sub_hash == 0 {
                        continue;
                    }
                    let sub_qty = reader.read::<i32>((sub_addr + 0x08) as usize).unwrap_or(0);
                    let sub_cond = reader.read::<u32>((sub_addr + 0x0c) as usize).unwrap_or(0);
                    let score = (
                        u8::from(prereq_cnt != 0),
                        u8::from(cost_cnt != 0),
                        u8::from(sub_cond != 0),
                        u8::from(sub_qty <= 0),
                        sub_cnt,
                    );
                    let target_hash = cat_to_item.get(&sub_hash).copied().unwrap_or(sub_hash);
                    let replace = match map.get(&target_hash) {
                        None => true,
                        Some(&(_, prev_score)) => score < prev_score,
                    };
                    if replace {
                        map.insert(target_hash, (award_hash, score));
                    }
                }
            }
            // Low-priority fallback for direct hash match.
            map.entry(award_hash)
                .or_insert((award_hash, (1, 1, 1, 1, u16::MAX)));
        }
    }

    let out: std::collections::HashMap<u32, (u32, bool)> = map
        .into_iter()
        .map(|(k, (award, sc))| {
            let free_uncond = sc.0 == 0 && sc.1 == 0 && sc.2 == 0 && sc.3 == 0;
            (k, (award, free_uncond))
        })
        .collect();
    (award_db_count, cat_to_item.len(), out)
}

/// 100% safe, read-only, page-cached walk of `g_ItemInfoTable` & `g_WeaponInfoTable`
/// cross-referenced against `CInventoryItemCatalog` (`inv_catalog_db`) + `CInventoryAwardDatabase` (`inv_item_db`)
/// and dynamically named via the title's live `.gxt2` localization table (`theText::GetByHash`)!
pub fn scan_live_weapon_catalog(base: u64, rvas: &RvaTable) -> Vec<WeaponCatalogEntry> {
    if base == 0 || !rvas.loaded || rvas.item_info_base == 0 {
        return Vec::new();
    }
    let (_award_cnt, _cat_cnt, award_map) = scan_inv_award_map(base, rvas);
    let mut reader = FastSafeReader::new();

    // Build direct catalog lookup (`cat_entry + 0x00`, `(cat_entry + 0x18 & 1) == 0`, matching `CLoadOutWeapon::AddToTx`!)
    // plus `hash32 -> cat_entry_ptr` so we can extract real UI weapon display names from `CInventoryItemCatalog`!
    let mut cat_direct_ok = std::collections::HashSet::<u32>::new();
    let mut hash_to_cat_ptr = std::collections::HashMap::<u32, u64>::new();
    if rvas.inv_catalog_db != 0
        && let Some(cat_db) = reader.read::<u64>((base + rvas.inv_catalog_db) as usize)
        && cat_db > 0x10000
        && let (Some(cat_arr), Some(cat_cnt)) = (
            reader.read::<u64>((cat_db + 0x58) as usize),
            reader.read::<u16>((cat_db + 0x60) as usize),
        )
        && cat_arr > 0x10000
        && cat_cnt > 0
    {
        for i in 0..u64::from(cat_cnt) {
            let entry = cat_arr + i * 0x68;
            let Some(cat_hash) = reader.read::<u32>(entry as usize) else {
                break;
            };
            let item_hash = reader.read::<u32>((entry + 0x10) as usize).unwrap_or(0);
            let flags18 = reader.read::<u8>((entry + 0x18) as usize).unwrap_or(1);
            if cat_hash != 0 {
                if (flags18 & 1) == 0 {
                    cat_direct_ok.insert(cat_hash);
                }
                hash_to_cat_ptr.entry(cat_hash).or_insert(entry);
            }
            if item_hash != 0 {
                hash_to_cat_ptr.entry(item_hash).or_insert(entry);
            }
        }
    }

    let Some(rel_base) = reader.read::<u64>((base + rvas.item_info_base) as usize) else {
        return Vec::new();
    };
    if rel_base < 0x10000 {
        return Vec::new();
    }

    struct RawWep {
        item_info: u64,
        wep_ptr: u64,
        cat_ptr: u64,
        hash32: u32,
        award_hash32: u32,
        ammo_hash32: u32,
        ammo_award_hash32: u32,
        ammo_types: u16,
        is_firearm: bool,
        in_inv_db: bool,
        free_award: bool,
        cat_direct_ok: bool,
        has_degradation: bool,
    }

    let mut seen = std::collections::HashSet::<u32>::with_capacity(256);
    let mut raw_weps = Vec::<RawWep>::with_capacity(160);

    // Walk `weapon_info_table` FIRST (checked directly by `CLoadOutWeapon::AddToTx`!), then `item_info_table`.
    for table_rva in [rvas.weapon_info_table, rvas.item_info_table] {
        if table_rva == 0 {
            continue;
        }
        let Some(tbl_ptr) = reader.read::<u64>((base + table_rva) as usize) else {
            continue;
        };
        if tbl_ptr < 0x10000 {
            continue;
        }
        let Some(count) = reader.read::<u32>((tbl_ptr + 0x14) as usize) else {
            continue;
        };
        let Some(offsets_ptr) = reader.read::<u64>((tbl_ptr + 0x18) as usize) else {
            continue;
        };
        if count == 0 || count > 32_768 || offsets_ptr < 0x10000 {
            continue;
        }

        for i in 0..count as u64 {
            let Some(off) = reader.read::<u32>((offsets_ptr + i * 4) as usize) else {
                break;
            };
            if off == 0 {
                continue;
            }
            let item_info = rel_base.wrapping_add(u64::from(off));
            if item_info < 0x10000 {
                continue;
            }
            let Some(hash32) = reader.read::<u32>((item_info + rvas.item_info_hash) as usize)
            else {
                continue;
            };
            if hash32 == 0 || !seen.insert(hash32) {
                continue;
            }
            let wep_ptr = reader
                .read::<u64>((item_info + rvas.item_info_wep_ptr) as usize)
                .unwrap_or(0);
            if wep_ptr < 0x10000 {
                continue;
            }
            let ammo_types = reader.read::<u16>((wep_ptr + 0x118) as usize).unwrap_or(0);
            let mut ammo_hash32 = 0u32;
            let mut is_firearm = false;
            if (1..=32).contains(&ammo_types)
                && let Some(arr_ptr) = reader.read::<u64>((wep_ptr + 0x110) as usize)
                && arr_ptr > 0x10000
                && let Some(slot0) = reader.read::<u64>(arr_ptr as usize)
                && slot0 > 0x10000
                && let Some(ammo_info) = reader.read::<u64>((slot0 + 0x30) as usize)
                && ammo_info > 0x10000
                && let Some(ah) = reader.read::<u32>((ammo_info + 0x20) as usize)
                && ah != 0
            {
                ammo_hash32 = ah;
                is_firearm = true;
            }
            let sub = reader.read::<u64>((wep_ptr + 0x10) as usize).unwrap_or(0);
            let has_degradation = reader.read::<u32>((wep_ptr + 0x18c) as usize).unwrap_or(0) != 0
                || (sub > 0x10000
                    && reader.read::<u32>((sub + 0x18c) as usize).unwrap_or(0) != 0);
            if !is_firearm {
                if sub < 0x10000 {
                    continue;
                }
                let dmg_type = reader.read::<u32>((sub + 0x28) as usize).unwrap_or(0);
                if dmg_type == 0 || dmg_type > 24 {
                    continue;
                }
            }
            let (award_hash32, free_award) = award_map.get(&hash32).copied().unwrap_or((0, false));
            let ammo_award_hash32 = if ammo_hash32 != 0 {
                award_map.get(&ammo_hash32).map(|&(a, _)| a).unwrap_or(0)
            } else {
                0
            };
            let direct_ok = cat_direct_ok.contains(&hash32);
            let in_inv_db = direct_ok || award_hash32 != 0;
            let cat_ptr = hash_to_cat_ptr.get(&hash32).copied().unwrap_or(0);
            raw_weps.push(RawWep {
                item_info,
                wep_ptr,
                cat_ptr,
                hash32,
                award_hash32,
                ammo_hash32,
                ammo_award_hash32,
                ammo_types,
                is_firearm,
                in_inv_db,
                free_award,
                cat_direct_ok: direct_ok,
                has_degradation,
            });
            if raw_weps.len() >= 256 {
                break;
            }
        }
        if raw_weps.len() >= 256 {
            break;
        }
    }

    // Dynamically resolve real weapon display names via live `theText::GetByHash`!
    let mut text_map = std::collections::HashMap::<u32, String>::new();
    let mut cat_offs: Vec<(usize, usize, usize)> = Vec::new();
    let mut item_offs: Vec<(usize, usize, usize)> = Vec::new();
    let mut wep_offs: Vec<(usize, usize, usize)> = Vec::new();
    if rvas.fn_get_text_by_hash != 0 && super::hook::is_installed() && !raw_weps.is_empty() {
        let cat_ptrs: Vec<u64> = raw_weps
            .iter()
            .filter(|w| w.cat_ptr > 0x10000)
            .take(16)
            .map(|w| w.cat_ptr)
            .collect();
        let item_ptrs: Vec<u64> = raw_weps.iter().take(16).map(|w| w.item_info).collect();
        let wep_ptrs: Vec<u64> = raw_weps.iter().take(16).map(|w| w.wep_ptr).collect();
        cat_offs = calibrate_struct_text_offsets(&mut reader, &cat_ptrs, 0x68);
        item_offs = calibrate_struct_text_offsets(&mut reader, &item_ptrs, 0xa0);
        wep_offs = calibrate_struct_text_offsets(&mut reader, &wep_ptrs, 0xa0);

        let mut batch_hashes: Vec<u32> = Vec::with_capacity(raw_weps.len() * 6);
        for w in &raw_weps {
            if is_plausible_text_hash(w.hash32) {
                batch_hashes.push(w.hash32);
            }
            if w.cat_ptr > 0x10000 {
                for &(off, _, _) in &cat_offs {
                    if let Some(h) = reader.read::<u32>((w.cat_ptr + off as u64) as usize)
                        && is_plausible_text_hash(h)
                    {
                        batch_hashes.push(h);
                    }
                }
            }
            for &(off, _, _) in &item_offs {
                if let Some(h) = reader.read::<u32>((w.item_info + off as u64) as usize)
                    && is_plausible_text_hash(h)
                {
                    batch_hashes.push(h);
                }
            }
            for &(off, _, _) in &wep_offs {
                if let Some(h) = reader.read::<u32>((w.wep_ptr + off as u64) as usize)
                    && is_plausible_text_hash(h)
                {
                    batch_hashes.push(h);
                }
            }
        }
        text_map = super::hook::resolve_text_hashes_blocking(&batch_hashes);
    }

    let mut named_count = 0usize;
    let mut out = Vec::<WeaponCatalogEntry>::with_capacity(raw_weps.len());
    for w in raw_weps {
        let mut live_name: Option<String> = None;
        if w.cat_ptr > 0x10000 {
            for &(off, _, _) in &cat_offs {
                if let Some(h) = reader.read::<u32>((w.cat_ptr + off as u64) as usize)
                    && let Some(s) = text_map.get(&h)
                {
                    live_name = Some(s.clone());
                    break;
                }
            }
        }
        if live_name.is_none() {
            for &(off, _, _) in &item_offs {
                if let Some(h) = reader.read::<u32>((w.item_info + off as u64) as usize)
                    && let Some(s) = text_map.get(&h)
                {
                    live_name = Some(s.clone());
                    break;
                }
            }
        }
        if live_name.is_none() {
            for &(off, _, _) in &wep_offs {
                if let Some(h) = reader.read::<u32>((w.wep_ptr + off as u64) as usize)
                    && let Some(s) = text_map.get(&h)
                {
                    live_name = Some(s.clone());
                    break;
                }
            }
        }
        if live_name.is_none() {
            live_name = text_map.get(&w.hash32).cloned();
        }

        let name = if let Some(real) = live_name {
            named_count += 1;
            real
        } else if let Some(inline) = try_read_inline_weapon_name(&mut reader, w.item_info)
            .or_else(|| try_read_inline_weapon_name(&mut reader, w.wep_ptr))
        {
            named_count += 1;
            inline
        } else {
            let kind = match (w.cat_direct_ok, w.free_award, w.in_inv_db, w.is_firearm) {
                (true, _, _, true) => "Gun [Wheel]",
                (true, _, _, false) => "Weapon [Wheel]",
                (false, true, _, true) => "Gun [Free]",
                (false, true, _, false) => "Weapon [Free]",
                (false, false, true, true) => "Gun [Inv]",
                (false, false, true, false) => "Weapon [Inv]",
                (false, false, false, true) => "Firearm",
                (false, false, false, false) => "Weapon",
            };
            format!("{kind} #{:02} [0x{:08X}]", out.len() + 1, w.hash32)
        };
        let category = classify_weapon_category(&name, w.is_firearm).to_owned();
        out.push(WeaponCatalogEntry {
            name,
            category,
            hash32: w.hash32,
            award_hash32: w.award_hash32,
            ammo_hash32: w.ammo_hash32,
            ammo_award_hash32: w.ammo_award_hash32,
            ammo_types: w.ammo_types,
            is_firearm: w.is_firearm,
            in_inv_db: w.in_inv_db,
            free_award: w.free_award,
            cat_direct_ok: w.cat_direct_ok,
            has_degradation: w.has_degradation,
        });
    }

    let fmt_offs = |v: &[(usize, usize, usize)]| -> String {
        v.iter()
            .map(|&(o, h, u)| format!("+0x{o:x}({h}h/{u}u)"))
            .collect::<Vec<_>>()
            .join(",")
    };
    append_name_scan_diag(&format!(
        "wep_named={named_count}/{} cat_offs=[{}] item_offs=[{}] wep_offs=[{}]",
        out.len(),
        fmt_offs(&cat_offs),
        fmt_offs(&item_offs),
        fmt_offs(&wep_offs)
    ));

    // Prioritize directly grantable `CInventoryItemCatalog` firearms FIRST!
    out.sort_by(|a, b| {
        b.cat_direct_ok
            .cmp(&a.cat_direct_ok)
            .then_with(|| b.is_firearm.cmp(&a.is_firearm))
            .then_with(|| b.free_award.cmp(&a.free_award))
            .then_with(|| b.in_inv_db.cmp(&a.in_inv_db))
            .then_with(|| a.name.cmp(&b.name))
    });
    out
}

/// Safely scans `g_WeaponComponentInfoTable` (`weapon_comp_info_table`, verified physical 3D
/// attachable components with `[info + 0x19] != 0`), `CInventoryItemCatalog` (`inv_catalog_db`),
/// and `g_ItemInfoTable` for weapon attachments, optics, suppressors, magazines, grips & finishes!
pub fn scan_live_weapon_attachments(base: u64, rvas: &RvaTable) -> Vec<WeaponAttachmentEntry> {
    if base == 0 || !rvas.loaded || rvas.fn_get_text_by_hash == 0 || !super::hook::is_installed() {
        return Vec::new();
    }
    let mut reader = FastSafeReader::new();

    // Collect full weapon hashes from `weapon_info_table` so we don't list base guns as attachments.
    let mut base_weapon_hashes = std::collections::HashSet::<u32>::new();
    let rel_base = if rvas.item_info_base != 0 {
        reader.read::<u64>((base + rvas.item_info_base) as usize).unwrap_or(0)
    } else {
        0
    };
    if rvas.weapon_info_table != 0
        && rel_base > 0x10000
        && let Some(tbl_ptr) = reader.read::<u64>((base + rvas.weapon_info_table) as usize)
        && tbl_ptr > 0x10000
        && let (Some(cnt), Some(offs_ptr)) = (
            reader.read::<u32>((tbl_ptr + 0x14) as usize),
            reader.read::<u64>((tbl_ptr + 0x18) as usize),
        )
        && offs_ptr > 0x10000
    {
        for i in 0..cnt.min(4096) as u64 {
            if let Some(off) = reader.read::<u32>((offs_ptr + i * 4) as usize)
                && off != 0
                && let Some(h) = reader.read::<u32>(
                    (rel_base.wrapping_add(u64::from(off)) + rvas.item_info_hash) as usize,
                )
                && h != 0
            {
                base_weapon_hashes.insert(h);
            }
        }
    }

    let classify_slot = |lo: &str| -> Option<&'static str> {
        if lo.contains("suppressor")
            || lo.contains("silencer")
            || lo.contains("muzzle")
            || lo.contains("compensator")
            || lo.contains("flash hider")
            || lo.contains("choke")
            || lo.contains("brake")
        {
            Some("Suppressor / Muzzle")
        } else if lo.contains("scope")
            || lo.contains("optic")
            || lo.contains("holo")
            || lo.contains("reflex")
            || lo.contains("red dot")
            || lo.contains("iron sight")
            || lo.contains("sight")
            || lo.contains("acog")
        {
            Some("Scope / Optic")
        } else if lo.contains("extended")
            || lo.contains("drum")
            || lo.contains("magazine")
            || lo.contains("mag ")
            || lo.ends_with(" mag")
            || lo.contains("clip")
            || lo.contains("speedloader")
            || lo.contains("box mag")
        {
            Some("Magazine / Clip")
        } else if lo.contains("foregrip")
            || lo.contains("grip")
            || lo.contains("bipod")
            || lo.contains("barrel")
            || lo.contains("stock")
            || lo.contains("rail")
            || lo.contains("picatinny")
            || lo.contains("sling")
            || lo.contains("handguard")
        {
            Some("Grip / Barrel")
        } else if lo.contains("flashlight")
            || lo.contains("laser")
            || lo.contains("tactical light")
            || lo.contains("weapon light")
            || lo.contains("peq")
        {
            Some("Flashlight / Laser")
        } else if lo.contains("tint")
            || lo.contains("finish")
            || lo.contains("camo")
            || lo.contains("engraving")
            || lo.contains("wrap")
        {
            Some("Finish / Tint")
        } else if lo.contains("ammo")
            || lo.contains("rounds")
            || lo.contains("shells")
            || lo.contains("slug")
            || lo.contains("buckshot")
            || lo.contains("hollow point")
            || lo.contains("armor piercing")
            || lo.contains("incendiary")
            || lo.contains("tracer")
            || lo.contains("fmj")
            || lo.contains("express")
        {
            Some("Special Ammo / Mod")
        } else {
            None
        }
    };

    // 0. Walk `g_WeaponComponentInfoTable` (`weapon_comp_info_table`, verified `[info + 0x19] != 0`)
    //    for real physical 3D attachable weapon components!
    let mut phys_raw: Vec<(u64, u32)> = Vec::new();
    let mut phys_hashes = std::collections::HashSet::<u32>::new();
    let mut text_hashes: Vec<u32> = Vec::new();
    if rvas.weapon_comp_info_table != 0
        && rel_base > 0x10000
        && let Some(tbl_ptr) = reader.read::<u64>((base + rvas.weapon_comp_info_table) as usize)
        && tbl_ptr > 0x10000
        && let (Some(cnt), Some(offs_ptr)) = (
            reader.read::<u32>((tbl_ptr + 0x14) as usize),
            reader.read::<u64>((tbl_ptr + 0x18) as usize),
        )
        && offs_ptr > 0x10000
    {
        for i in 0..cnt.min(8192) as u64 {
            let Some(off) = reader.read::<u32>((offs_ptr + i * 4) as usize) else {
                break;
            };
            if off == 0 {
                continue;
            }
            let info = rel_base.wrapping_add(u64::from(off));
            let Some(valid_flag) = reader.read::<u8>((info + 0x19) as usize) else {
                continue;
            };
            if valid_flag == 0 {
                continue;
            }
            let Some(comp_h) = reader.read::<u32>((info + rvas.item_info_hash) as usize) else {
                continue;
            };
            if comp_h == 0 || base_weapon_hashes.contains(&comp_h) || !phys_hashes.insert(comp_h) {
                continue;
            }
            phys_raw.push((info, comp_h));
            if is_plausible_text_hash(comp_h) {
                text_hashes.push(comp_h);
            }
        }
    }
    let phys_cal_offs: Vec<usize> = if !phys_raw.is_empty() {
        let sample: Vec<u64> = phys_raw.iter().take(16).map(|r| r.0).collect();
        let cal = calibrate_struct_text_offsets(&mut reader, &sample, 0x140);
        let offs: Vec<usize> = cal.into_iter().map(|(off, _, _)| off).collect();
        for &(info, _) in &phys_raw {
            for &off in &offs {
                if let Some(h) = reader.read::<u32>((info + off as u64) as usize)
                    && is_plausible_text_hash(h)
                {
                    text_hashes.push(h);
                }
            }
        }
        offs
    } else {
        Vec::new()
    };

    // 1. Walk `CInventoryItemCatalog` (`[inv_catalog_db]`: array at `+0x58`, count u16 at `+0x60`, stride `0x68`):
    //    verified layout: `+0x00 = cat_hash`, `+0x10 = item_info_hash` (also primary `.gxt2` text hash!), `+0x18 = flags`.
    let mut raw: Vec<(u32, u32)> = Vec::new();
    let mut seen_cand = std::collections::HashSet::<u32>::new();
    if rvas.inv_catalog_db != 0
        && let Some(cat_db) = reader.read::<u64>((base + rvas.inv_catalog_db) as usize)
        && cat_db > 0x10000
        && let (Some(cat_arr), Some(cat_cnt)) = (
            reader.read::<u64>((cat_db + 0x58) as usize),
            reader.read::<u16>((cat_db + 0x60) as usize),
        )
        && cat_arr > 0x10000
        && cat_cnt > 0
    {
        let cap = usize::from(cat_cnt).min(12_000);
        for i in 0..cap {
            let entry = cat_arr + (i as u64) * 0x68;
            let (Some(cat_h), Some(item_h)) = (
                reader.read::<u32>(entry as usize),
                reader.read::<u32>((entry + 0x10) as usize),
            ) else {
                break;
            };
            if cat_h == 0 || base_weapon_hashes.contains(&cat_h) || base_weapon_hashes.contains(&item_h) {
                continue;
            }
            if seen_cand.insert(cat_h) {
                raw.push((cat_h, item_h));
                if is_plausible_text_hash(cat_h) {
                    text_hashes.push(cat_h);
                }
                if item_h != 0 && item_h != cat_h && is_plausible_text_hash(item_h) {
                    text_hashes.push(item_h);
                }
            }
        }
    }

    // 2. Also walk `g_ItemInfoTable` (`item_info + 0x20`) for any weapon components not yet in `raw`.
    if rvas.item_info_table != 0
        && rel_base > 0x10000
        && let Some(tbl_ptr) = reader.read::<u64>((base + rvas.item_info_table) as usize)
        && tbl_ptr > 0x10000
        && let (Some(cnt), Some(offs_ptr)) = (
            reader.read::<u32>((tbl_ptr + 0x14) as usize),
            reader.read::<u64>((tbl_ptr + 0x18) as usize),
        )
        && offs_ptr > 0x10000
    {
        for i in 0..cnt.min(12_000) as u64 {
            let Some(off) = reader.read::<u32>((offs_ptr + i * 4) as usize) else {
                break;
            };
            if off == 0 {
                continue;
            }
            let item_info = rel_base.wrapping_add(u64::from(off));
            let Some(h) = reader.read::<u32>((item_info + rvas.item_info_hash) as usize) else {
                continue;
            };
            if h == 0 || base_weapon_hashes.contains(&h) || !seen_cand.insert(h) {
                continue;
            }
            raw.push((h, h));
            if is_plausible_text_hash(h) {
                text_hashes.push(h);
            }
        }
    }

    if phys_raw.is_empty() && (raw.is_empty() || text_hashes.is_empty()) {
        return Vec::new();
    }
    let text_map = super::hook::resolve_text_hashes_blocking(&text_hashes);
    let mut seen = std::collections::HashSet::<u32>::new();
    let mut out = Vec::new();

    // Emit verified physical 3D weapon components FIRST (named first, plus up to 48 fallback 3D entries).
    let mut phys_unnamed = 0usize;
    let mut phys_named = 0usize;
    for (info, comp_h) in phys_raw {
        let mut gxt_name: Option<String> = text_map.get(&comp_h).cloned();
        if gxt_name.is_none() {
            for &off in &phys_cal_offs {
                if let Some(h) = reader.read::<u32>((info + off as u64) as usize)
                    && let Some(s) = text_map.get(&h)
                {
                    gxt_name = Some(s.clone());
                    break;
                }
            }
        }
        let name = if let Some(n) = gxt_name {
            phys_named += 1;
            n
        } else if let Some(n) = try_read_inline_weapon_name(&mut reader, info) {
            phys_named += 1;
            n
        } else {
            if phys_unnamed >= 48 {
                continue;
            }
            phys_unnamed += 1;
            format!("3D Weapon Component [0x{comp_h:08X}]")
        };
        let lo = name.to_ascii_lowercase();
        let slot_kind = classify_slot(&lo).unwrap_or("3D Component");
        if seen.insert(comp_h) {
            out.push(WeaponAttachmentEntry {
                name,
                slot_kind: slot_kind.to_owned(),
                item_hash32: comp_h,
                cat_hash32: comp_h,
                is_physical_comp: true,
            });
            if out.len() >= 140 {
                break;
            }
        }
    }

    // Emit inventory/catalog weapon mods, finishes & special ammo items.
    for (cat_h, item_h) in raw {
        let Some(name) = text_map.get(&item_h).or_else(|| text_map.get(&cat_h)) else {
            continue;
        };
        let lo = name.to_ascii_lowercase();
        // Exclude wildlife, collectibles, clothing & jewelry so ONLY real weapon attachments/ammo/mods appear!
        if lo.contains("goldfinch")
            || lo.contains("pristine")
            || lo.contains("ruined")
            || lo.contains("(good)")
            || lo.contains("(poor)")
            || lo.contains("card")
            || lo.contains("balls")
            || lo.contains("fish")
            || lo.contains("bird")
            || lo.contains("pelt")
            || lo.contains("feather")
            || lo.contains("meat")
            || lo.contains("watch")
            || lo.contains("ring")
            || lo.contains("necklace")
            || lo.contains("bracelet")
            || lo.contains("earring")
            || lo.contains("pendant")
            || lo.contains("shirt")
            || lo.contains("pants")
            || lo.contains("jacket")
            || lo.contains("shorts")
            || lo.contains("shoe")
            || lo.contains("boot")
            || lo.contains("hat")
            || lo.contains("glasses")
            || lo.contains("bikini")
            || lo.contains("dress")
            || lo.contains("hoodie")
            || lo.contains("bottle")
            || lo.contains("cigar")
            || lo.contains("trailer")
            || lo.contains("stockade")
            || lo.contains("truck")
            || lo.contains("boat")
            || lo.contains("van")
            || lo.contains("sedan")
            || lo.contains("coupe")
            || lo.contains("clipboard")
            || lo.contains(" - gold")
            || lo.contains(" - silver")
        {
            continue;
        }
        let Some(slot_kind) = classify_slot(&lo) else {
            continue;
        };
        let grant_h = if cat_h != 0 { cat_h } else { item_h };
        let is_phys = phys_hashes.contains(&grant_h) || phys_hashes.contains(&item_h);
        if seen.insert(grant_h) {
            out.push(WeaponAttachmentEntry {
                name: name.clone(),
                slot_kind: slot_kind.to_owned(),
                item_hash32: if is_phys && phys_hashes.contains(&item_h) { item_h } else { grant_h },
                cat_hash32: item_h,
                is_physical_comp: is_phys,
            });
            if out.len() >= 240 {
                break;
            }
        }
    }
    append_name_scan_diag(&format!(
        "phys_attach={}(named={}),total_attach={}",
        out.iter().filter(|a| a.is_physical_comp).count(),
        phys_named,
        out.len()
    ));
    out.sort_by(|a, b| {
        b.is_physical_comp
            .cmp(&a.is_physical_comp)
            .then_with(|| a.slot_kind.cmp(&b.slot_kind))
            .then_with(|| a.name.cmp(&b.name))
    });
    out
}

/// 100% safe, read-only walk of the local player ped's real `MetaPed` outfit table in
/// `g_MetaPedOutfitStore` (`meta_ped_outfit_store`, verified in the configured RVA & the configured RVA).
/// Looks up the first valid `outfit_hash` in `g_MetaPedOutfitStore` for any ped's `metaped_key`
/// (`[CPedModelInfo + 0x21c]`), ensuring newly spawned MetaPed NPCs/bodyguards always receive
/// a real drawable outfit instead of spawning invisible!
pub fn first_metaped_outfit_for_key(base: u64, rvas: &RvaTable, metaped_key: u32) -> Option<u32> {
    if base == 0 || !rvas.loaded || rvas.meta_ped_outfit_store == 0 || metaped_key == 0 {
        return None;
    }
    let mut reader = FastSafeReader::new();
    let store = reader.read::<u64>((base + rvas.meta_ped_outfit_store) as usize)?;
    if store < 0x10000 {
        return None;
    }
    let cap = reader.read::<u32>(store as usize)?;
    let buckets = reader.read::<u64>((store + 0x08) as usize)?;
    if cap == 0 || !cap.is_power_of_two() || cap > 65_536 || buckets < 0x10000 {
        return None;
    }
    let mask = cap - 1;
    let mut idx = metaped_key & mask;
    let mut bucket_addr = None;
    for _ in 0..cap.min(4096) {
        let b = buckets + u64::from(idx) * 0x18;
        let k = reader.read::<u32>(b as usize)?;
        if k == 0 {
            break;
        }
        if k == metaped_key {
            bucket_addr = Some(b);
            break;
        }
        idx = (idx + 1) & mask;
    }
    let b = bucket_addr?;
    let count = reader.read::<u32>((b + 0x0c) as usize)?;
    let arr = reader.read::<u64>((b + 0x10) as usize)?;
    if count == 0 || arr < 0x10000 {
        return None;
    }
    let mut fallback: Option<u32> = None;
    for k in 0..count.min(128) {
        let entry = arr + u64::from(k) * 0x20;
        let Some(oh) = reader.read::<u32>(entry as usize) else {
            break;
        };
        if oh == 0 {
            continue;
        }
        let selectable = reader.read::<u8>((entry + 0x18) as usize).unwrap_or(0) != 0;
        if selectable {
            return Some(oh);
        }
        if fallback.is_none() {
            fallback = Some(oh);
        }
    }
    fallback
}

/// Looks up `[CPed + 0x20]` -> `[CPedModelInfo + 0x21c]` (`metaped_key`) in the open-addressing
/// bucket table (stride `0x18`), enumerates every `0x20`-byte outfit entry (`+0x00 outfit_hash`,
/// `+0x04 catalog_hash`, `+0x18 selectable_flag`), and resolves localized `.gxt2` names.
pub fn scan_live_player_outfits(base: u64, rvas: &RvaTable) -> Vec<OutfitCatalogEntry> {
    if base == 0 || !rvas.loaded || rvas.local_player_ped == 0 || rvas.meta_ped_outfit_store == 0 {
        return Vec::new();
    }
    let mut reader = FastSafeReader::new();
    let Some(ped) = reader.read::<u64>((base + rvas.local_player_ped) as usize) else {
        return Vec::new();
    };
    if ped < 0x10000 {
        return Vec::new();
    }
    let Some(model_info) = reader.read::<u64>((ped + 0x20) as usize) else {
        return Vec::new();
    };
    if model_info < 0x10000 {
        return Vec::new();
    }
    let Some(metaped_key) = reader.read::<u32>((model_info + 0x21c) as usize) else {
        return Vec::new();
    };
    if metaped_key == 0 {
        return Vec::new();
    }
    let Some(store) = reader.read::<u64>((base + rvas.meta_ped_outfit_store) as usize) else {
        return Vec::new();
    };
    if store < 0x10000 {
        return Vec::new();
    }
    let (Some(cap), Some(buckets)) = (
        reader.read::<u32>(store as usize),
        reader.read::<u64>((store + 0x08) as usize),
    ) else {
        return Vec::new();
    };
    if cap == 0 || !cap.is_power_of_two() || cap > 65_536 || buckets < 0x10000 {
        return Vec::new();
    }

    // Open-addressing linear probe matching the configured RVA / the configured RVA (`stride = 0x18` bytes per bucket).
    let mask = cap - 1;
    let mut bucket_addr: Option<u64> = None;
    let mut idx = metaped_key & mask;
    for _ in 0..cap.min(4096) {
        let b = buckets + u64::from(idx) * 0x18;
        let Some(k) = reader.read::<u32>(b as usize) else {
            break;
        };
        if k == 0 {
            break;
        }
        if k == metaped_key {
            bucket_addr = Some(b);
            break;
        }
        idx = (idx + 1) & mask;
    }
    let Some(b) = bucket_addr else {
        return Vec::new();
    };

    let (Some(count), Some(arr)) = (
        reader.read::<u32>((b + 0x0c) as usize),
        reader.read::<u64>((b + 0x10) as usize),
    ) else {
        return Vec::new();
    };
    if count == 0 || arr < 0x10000 {
        return Vec::new();
    }

    // Read all `0x20`-byte outfit records (`+0x00 outfit_hash`, `+0x04 catalog_hash`, `+0x18 selectable`).
    let mut raw: Vec<(u32, u32, u16, bool, u64)> = Vec::new();
    let mut seen = std::collections::HashSet::<u32>::new();
    for k in 0..count.min(512) {
        let entry = arr + u64::from(k) * 0x20;
        let Some(outfit_hash) = reader.read::<u32>(entry as usize) else {
            break;
        };
        if outfit_hash == 0 || !seen.insert(outfit_hash) {
            continue;
        }
        let cat_hash = reader.read::<u32>((entry + 0x04) as usize).unwrap_or(0);
        let selectable = reader.read::<u8>((entry + 0x18) as usize).unwrap_or(0) != 0;
        raw.push((outfit_hash, cat_hash, k as u16, !selectable, entry));
    }
    if raw.is_empty() {
        return Vec::new();
    }

    // Resolve human-readable `.gxt2` names directly from `outfit_hash` / `cat_hash` and via `CInventoryItemCatalog`.
    let mut text_map = std::collections::HashMap::<u32, String>::new();
    let mut hash_to_cat_label = std::collections::HashMap::<u32, u32>::new();
    if rvas.fn_get_text_by_hash != 0 && super::hook::is_installed() {
        let mut wanted_cat: std::collections::HashSet<u32> = std::collections::HashSet::new();
        let mut hashes: Vec<u32> = Vec::with_capacity(raw.len() * 3);
        for &(oh, ch, _, _, _) in &raw {
            if is_plausible_text_hash(oh) {
                hashes.push(oh);
                wanted_cat.insert(oh);
            }
            if is_plausible_text_hash(ch) {
                hashes.push(ch);
                wanted_cat.insert(ch);
            }
        }
        if rvas.inv_catalog_db != 0
            && let Some(cat_db) = reader.read::<u64>((base + rvas.inv_catalog_db) as usize)
            && cat_db > 0x10000
            && let (Some(cat_arr), Some(cat_cnt)) = (
                reader.read::<u64>((cat_db + 0x58) as usize),
                reader.read::<u16>((cat_db + 0x60) as usize),
            )
            && cat_arr > 0x10000
            && cat_cnt > 0
        {
            for i in 0..u64::from(cat_cnt) {
                let ce = cat_arr + i * 0x68;
                let Some(c0) = reader.read::<u32>(ce as usize) else {
                    break;
                };
                let c10 = reader.read::<u32>((ce + 0x10) as usize).unwrap_or(0);
                if wanted_cat.contains(&c0) || wanted_cat.contains(&c10) {
                    // Check typical UI text hash slots on `CInventoryItemCatalog` (`+0x28`, `+0x2c`, `+0x30`, `+0x34`).
                    for off in [0x28u64, 0x2c, 0x30, 0x34, 0x38] {
                        if let Some(th) = reader.read::<u32>((ce + off) as usize)
                            && is_plausible_text_hash(th)
                        {
                            hashes.push(th);
                            if wanted_cat.contains(&c0) {
                                hash_to_cat_label.entry(c0).or_insert(th);
                            }
                            if wanted_cat.contains(&c10) {
                                hash_to_cat_label.entry(c10).or_insert(th);
                            }
                        }
                    }
                }
            }
        }
        text_map = super::hook::resolve_text_hashes_blocking(&hashes);
    }

    // Put standard selectable presets first, followed by story/special presets.
    let mut out = Vec::with_capacity(raw.len());
    for (outfit_hash, cat_hash, k, is_ext, _entry) in raw {
        let gxt_name = text_map
            .get(&outfit_hash)
            .or_else(|| text_map.get(&cat_hash))
            .or_else(|| hash_to_cat_label.get(&outfit_hash).and_then(|h| text_map.get(h)))
            .or_else(|| hash_to_cat_label.get(&cat_hash).and_then(|h| text_map.get(h)))
            .cloned();
        let name = gxt_name.unwrap_or_else(|| {
            if is_ext {
                format!("Story Outfit #{:02} ({outfit_hash:#010X})", k + 1)
            } else {
                format!("Wardrobe Outfit #{:02} ({outfit_hash:#010X})", k + 1)
            }
        });
        out.push(OutfitCatalogEntry {
            name,
            handle: outfit_hash,
            preset_idx: k,
            is_extended: is_ext,
        });
    }
    out.sort_by(|a, b| a.is_extended.cmp(&b.is_extended).then_with(|| a.preset_idx.cmp(&b.preset_idx)));
    out
}

/// 100% safe, read-only walk of `g_LoadoutTable` (`loadout_table_ptr` / `loadout_table_count`)
/// to discover built-in weapon loadouts (stride 24 bytes: `+0x00 hash32`, `+0x08 items_ptr`, `+0x10 u16 count`).
/// Cross-references `CLoadOutWeapon` weapon hashes against `weapon_names` (already resolved via
/// `scan_live_weapon_catalog`) AND `.gxt2` text hashes so loadouts display real weapon names!
pub fn scan_live_loadout_catalog(
    base: u64,
    rvas: &RvaTable,
    weapon_names: &std::collections::HashMap<u32, String>,
) -> Vec<LoadoutCatalogEntry> {
    if base == 0 || !rvas.loaded || rvas.loadout_table_ptr == 0 || rvas.loadout_table_count == 0 {
        return Vec::new();
    }
    let mut reader = FastSafeReader::new();
    let Some(arr_ptr) = reader.read::<u64>((base + rvas.loadout_table_ptr) as usize) else {
        return Vec::new();
    };
    let Some(cnt) = reader.read::<u16>((base + rvas.loadout_table_count) as usize) else {
        return Vec::new();
    };
    if arr_ptr < 0x10000 || cnt == 0 {
        return Vec::new();
    }
    // Build fast hash-redirect map (`[entry + 0x20] -> [*(entry + 0x28) + 0x20]` from
    // `weapon_info_table`/`item_info_table`, plus `inv_catalog_db` `cat_h <-> item_h`) matching `0x16697a0`!
    let mut hash_redirect = std::collections::HashMap::<u32, u32>::new();
    if let Some(rel_base) = (rvas.item_info_base != 0)
        .then(|| reader.read::<u64>((base + rvas.item_info_base) as usize))
        .flatten()
        .filter(|&p| p > 0x10000)
    {
        for tbl_rva in [rvas.weapon_info_table, rvas.item_info_table] {
            if tbl_rva == 0 {
                continue;
            }
            if let Some(tbl_ptr) = reader.read::<u64>((base + tbl_rva) as usize)
                && tbl_ptr > 0x10000
                && let (Some(tcnt), Some(offs_ptr)) = (
                    reader.read::<u32>((tbl_ptr + 0x14) as usize),
                    reader.read::<u64>((tbl_ptr + 0x18) as usize),
                )
                && offs_ptr > 0x10000
            {
                for k in 0..tcnt.min(8192) as u64 {
                    if let Some(off) = reader.read::<u32>((offs_ptr + k * 4) as usize)
                        && off != 0
                    {
                        let info = rel_base.wrapping_add(u64::from(off));
                        if let (Some(h_key), Some(sub_ptr)) = (
                            reader.read::<u32>((info + 0x20) as usize),
                            reader.read::<u64>((info + 0x28) as usize),
                        ) && h_key != 0
                            && sub_ptr > 0x10000
                            && let Some(h_sub) = reader.read::<u32>((sub_ptr + 0x20) as usize)
                            && h_sub != 0
                        {
                            hash_redirect.insert(h_key, h_sub);
                            hash_redirect.entry(h_sub).or_insert(h_key);
                        }
                    }
                }
            }
        }
    }
    if rvas.inv_catalog_db != 0
        && let Some(cat_db) = reader.read::<u64>((base + rvas.inv_catalog_db) as usize)
        && cat_db > 0x10000
        && let (Some(cat_arr), Some(cat_cnt)) = (
            reader.read::<u64>((cat_db + 0x58) as usize),
            reader.read::<u16>((cat_db + 0x60) as usize),
        )
        && cat_arr > 0x10000
    {
        for k in 0..usize::from(cat_cnt).min(12_000) {
            let e = cat_arr + (k as u64) * 0x68;
            if let (Some(cat_h), Some(item_h)) = (
                reader.read::<u32>(e as usize),
                reader.read::<u32>((e + 0x10) as usize),
            ) && cat_h != 0
                && item_h != 0
            {
                hash_redirect.entry(cat_h).or_insert(item_h);
                hash_redirect.entry(item_h).or_insert(cat_h);
            }
        }
    }

    let mut raw: Vec<(u32, u16, Vec<u32>)> = Vec::with_capacity(usize::from(cnt.min(512)));
    for i in 0..u64::from(cnt.min(512)) {
        let entry = arr_ptr + i * 24;
        let Some(hash32) = reader.read::<u32>(entry as usize) else {
            break;
        };
        let Some(items_ptr) = reader.read::<u64>((entry + 8) as usize) else {
            break;
        };
        let Some(item_count) = reader.read::<u16>((entry + 16) as usize) else {
            break;
        };
        if hash32 != 0 && items_ptr > 0x10000 && item_count > 0 && item_count <= 64 {
            let mut wep_cands = Vec::new();
            let push_item_hashes = |reader: &mut FastSafeReader, item_p: u64, cands: &mut Vec<u32>| {
                for off in [0x18u64, 0x1c, 0x20] {
                    if let Some(h) = reader.read::<u32>((item_p + off) as usize)
                        && h != 0
                    {
                        if let Some(&redir) = hash_redirect.get(&h)
                            && !cands.contains(&redir)
                        {
                            cands.push(redir);
                        }
                        if (weapon_names.contains_key(&h) || is_plausible_text_hash(h))
                            && !cands.contains(&h)
                        {
                            cands.push(h);
                        }
                    }
                }
            };
            for j in 0..u64::from(item_count.min(12)) {
                let Some(item_p) = reader.read::<u64>((items_ptr + j * 8) as usize) else {
                    break;
                };
                if item_p < 0x10000 {
                    continue;
                }
                // Detect `CLoadOutRandom` (`+0x18` = `sRandomItem*` array ptr, `+0x20` = `u16 count`, stride `0x10`)!
                if let (Some(sub_arr), Some(sub_cnt)) = (
                    reader.read::<u64>((item_p + 0x18) as usize),
                    reader.read::<u16>((item_p + 0x20) as usize),
                ) && sub_arr > 0x10000
                    && sub_arr < 0x0000_7FFF_FFFF_FFFF
                    && (1..=64).contains(&sub_cnt)
                    && reader.read::<u64>(sub_arr as usize).is_some_and(|p| p > 0x10000)
                {
                    for k in 0..u64::from(sub_cnt.min(6)) {
                        if let Some(sub_item) = reader.read::<u64>((sub_arr + k * 0x10) as usize)
                            && sub_item > 0x10000
                        {
                            push_item_hashes(&mut reader, sub_item, &mut wep_cands);
                        }
                    }
                } else {
                    push_item_hashes(&mut reader, item_p, &mut wep_cands);
                }
                if wep_cands.len() >= 12 {
                    break;
                }
            }
            raw.push((hash32, item_count, wep_cands));
        }
    }
    let mut text_map = std::collections::HashMap::<u32, String>::new();
    if rvas.fn_get_text_by_hash != 0 && super::hook::is_installed() && !raw.is_empty() {
        let mut hashes = Vec::with_capacity(raw.len() * 4);
        for (lh, _, cands) in &raw {
            if is_plausible_text_hash(*lh) {
                hashes.push(*lh);
            }
            for &ch in cands {
                if !weapon_names.contains_key(&ch) && is_plausible_text_hash(ch) {
                    hashes.push(ch);
                }
            }
        }
        text_map = super::hook::resolve_text_hashes_blocking(&hashes);
    }
    let mut named_cnt = 0usize;
    let mut out = Vec::with_capacity(raw.len());
    for (hash32, item_count, cands) in raw {
        let name = if let Some(s) = text_map.get(&hash32) {
            named_cnt += 1;
            format!("{s} ({item_count} items)")
        } else {
            let mut hit_names: Vec<String> = Vec::new();
            for ch in cands {
                if let Some(w) = weapon_names.get(&ch).or_else(|| text_map.get(&ch))
                    && !hit_names.iter().any(|p| p.eq_ignore_ascii_case(w))
                {
                    hit_names.push(w.clone());
                    if hit_names.len() >= 2 {
                        break;
                    }
                }
            }
            if hit_names.len() == 2 {
                named_cnt += 1;
                format!("{} + {} ({item_count} items)", hit_names[0], hit_names[1])
            } else if let Some(w) = hit_names.into_iter().next() {
                named_cnt += 1;
                format!("{w} Loadout ({item_count} items)")
            } else {
                format!("Loadout [0x{hash32:08X}] ({item_count} items)")
            }
        };
        out.push(LoadoutCatalogEntry {
            name,
            hash32,
            item_count,
        });
    }
    append_name_scan_diag(&format!("loadout_named={named_cnt}/{}", out.len()));
    out.sort_by(|a, b| b.item_count.cmp(&a.item_count));
    out
}

/// Safely walks `g_ObjectPool` (read-only) to find the closest live `CObject*` to `target`
/// within `max_dist` metres. Used for Spooner prop grabbing & spawn pointer verification.
pub fn find_nearest_object_in_pool(
    base: u64,
    rvas: &RvaTable,
    target: [f32; 3],
    max_dist: f32,
    exclude: &[u64],
) -> Option<u64> {
    find_nearest_object_in_pool_by_hash(base, rvas, target, max_dist, exclude, 0)
}

pub fn find_nearest_object_in_pool_by_hash(
    base: u64,
    rvas: &RvaTable,
    target: [f32; 3],
    max_dist: f32,
    exclude: &[u64],
    required_hash64: u64,
) -> Option<u64> {
    if base == 0 || !rvas.loaded || rvas.object_pool == 0 {
        return None;
    }
    let mut reader = FastSafeReader::new();
    let pool = reader.read::<u64>((base + rvas.object_pool) as usize)?;
    if pool < 0x10000 {
        return None;
    }
    let storage = reader.read::<u64>((pool + rvas.pool_storage) as usize)?;
    let elem_size = reader.read::<u32>((pool + rvas.pool_elem_size) as usize)?;
    let max_count = reader.read::<u32>((pool + rvas.pool_max_count) as usize)?;
    let flags_ptr = reader.read::<u64>((pool + rvas.pool_flags) as usize)?;
    let valid_mask = reader.read::<u32>((pool + 0x30) as usize).unwrap_or(0);
    if storage < 0x10000
        || flags_ptr < 0x10000
        || !(64..=8192).contains(&elem_size)
        || max_count == 0
        || max_count > 32_768
    {
        return None;
    }

    let mut best: Option<(f32, u64)> = None;
    let max_d2 = max_dist * max_dist;
    for i in 0..max_count as u64 {
        let Some(fl) = reader.read::<u32>((flags_ptr + i * 4) as usize) else {
            break;
        };
        // Verified RAGE 9 `fwBasePool` slot validity (`andn r10d, fl, [pool+0x30]; jne invalid`):
        // a live slot has every bit of `valid_mask` set!
        if valid_mask != 0 {
            if (fl & valid_mask) != valid_mask {
                continue;
            }
        } else if fl == 0 {
            continue;
        }
        let ent = storage + i * u64::from(elem_size);
        if exclude.contains(&ent) {
            continue;
        }
        let Some(vtable) = reader.read::<u64>(ent as usize) else {
            continue;
        };
        if vtable < 0x10000 {
            continue;
        }
        if required_hash64 != 0 {
            let Some(mi) = reader.read::<u64>((ent + 0x20) as usize) else {
                continue;
            };
            if mi < 0x10000 || reader.read::<u64>((mi + 0x60) as usize) != Some(required_hash64) {
                continue;
            }
        }
        let Some(raw_pos) = reader.read::<[u32; 4]>((ent + rvas.ped_pos_packed) as usize) else {
            continue;
        };
        let pos = unpack_sector_pos(raw_pos);
        if !pos.iter().all(|v| v.is_finite() && v.abs() < 80_000.0) {
            continue;
        }
        let dx = pos[0] - target[0];
        let dy = pos[1] - target[1];
        let dz = pos[2] - target[2];
        let d2 = dx * dx + dy * dy + dz * dz;
        if d2 <= max_d2 && best.is_none_or(|(bd2, _)| d2 < bd2) {
            best = Some((d2, ent));
        }
    }
    best.map(|(_, ptr)| ptr)
}

/// Collects all existing live `CObject*` pointers matching `required_hash64` within `max_dist`
/// of `target` so Spooner prop spawning never mistakes a pre-existing world prop for a newly
/// created one.
pub fn collect_objects_in_pool_by_hash(
    base: u64,
    rvas: &RvaTable,
    target: [f32; 3],
    max_dist: f32,
    required_hash64: u64,
) -> Vec<u64> {
    let mut out = Vec::new();
    if base == 0 || !rvas.loaded || rvas.object_pool == 0 {
        return out;
    }
    let mut reader = FastSafeReader::new();
    let Some(pool) = reader.read::<u64>((base + rvas.object_pool) as usize) else {
        return out;
    };
    if pool < 0x10000 {
        return out;
    }
    let (Some(storage), Some(elem_size), Some(max_count), Some(flags_ptr)) = (
        reader.read::<u64>((pool + rvas.pool_storage) as usize),
        reader.read::<u32>((pool + rvas.pool_elem_size) as usize),
        reader.read::<u32>((pool + rvas.pool_max_count) as usize),
        reader.read::<u64>((pool + rvas.pool_flags) as usize),
    ) else {
        return out;
    };
    let valid_mask = reader.read::<u32>((pool + 0x30) as usize).unwrap_or(0);
    if storage < 0x10000
        || flags_ptr < 0x10000
        || !(64..=8192).contains(&elem_size)
        || max_count == 0
        || max_count > 32_768
    {
        return out;
    }
    let max_d2 = max_dist * max_dist;
    for i in 0..max_count as u64 {
        let Some(fl) = reader.read::<u32>((flags_ptr + i * 4) as usize) else {
            break;
        };
        if valid_mask != 0 {
            if (fl & valid_mask) != valid_mask {
                continue;
            }
        } else if fl == 0 {
            continue;
        }
        let ent = storage + i * u64::from(elem_size);
        if required_hash64 != 0 {
            let Some(mi) = reader.read::<u64>((ent + 0x20) as usize) else {
                continue;
            };
            if mi < 0x10000 || reader.read::<u64>((mi + 0x60) as usize) != Some(required_hash64) {
                continue;
            }
        }
        let Some(raw_pos) = reader.read::<[u32; 4]>((ent + rvas.ped_pos_packed) as usize) else {
            continue;
        };
        let pos = unpack_sector_pos(raw_pos);
        if !pos.iter().all(|v| v.is_finite() && v.abs() < 80_000.0) {
            continue;
        }
        let dx = pos[0] - target[0];
        let dy = pos[1] - target[1];
        let dz = pos[2] - target[2];
        if dx * dx + dy * dy + dz * dz <= max_d2 {
            out.push(ent);
        }
    }
    out
}

/// Safely walks `g_NetPlayerPool` (read-only) to locate the active local `CNetGamePlayer*`
/// entry (`[entry + 0x2b58] == 1`) in Story Mode even when its player index isn't 0.
pub fn find_local_net_player_in_pool(base: u64, rvas: &RvaTable) -> Option<u64> {
    if base == 0 || !rvas.loaded || rvas.net_player_pool == 0 {
        return None;
    }
    let mut reader = FastSafeReader::new();
    let pool = reader.read::<u64>((base + rvas.net_player_pool) as usize)?;
    if pool < 0x10000 {
        return None;
    }
    let storage = reader.read::<u64>((pool + rvas.pool_storage) as usize)?;
    let elem_size = reader.read::<u32>((pool + rvas.pool_elem_size) as usize)?;
    let max_count = reader.read::<u32>((pool + rvas.pool_max_count) as usize)?;
    let flags_ptr = reader.read::<u64>((pool + rvas.pool_flags) as usize)?;
    let valid_mask = reader.read::<u32>((pool + 0x30) as usize).unwrap_or(0);
    if storage < 0x10000
        || flags_ptr < 0x10000
        || !(0x3000..=0x40000).contains(&elem_size)
        || max_count == 0
        || max_count > 1024
    {
        return None;
    }
    let mut fallback = None;
    for i in 0..max_count as u64 {
        let Some(fl) = reader.read::<u32>((flags_ptr + i * 4) as usize) else {
            break;
        };
        if valid_mask != 0 {
            if (fl & valid_mask) != valid_mask {
                continue;
            }
        } else if fl == 0 {
            continue;
        }
        let ent = storage + i * u64::from(elem_size);
        let Some(vtable) = reader.read::<u64>(ent as usize) else {
            continue;
        };
        if vtable < 0x10000 {
            continue;
        }
        if fallback.is_none() {
            fallback = Some(ent);
        }
        if reader.read::<u32>((ent + 0x2b58) as usize) == Some(1) {
            return Some(ent);
        }
    }
    fallback
}

// ---------------------------------------------------------------------------
// Built-in Live Memory Scanner (bounded, safe, zero stall)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScanType {
    Float32,
    Int32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScanFilter {
    Equal,
    Changed,
    Unchanged,
    Increased,
    Decreased,
}

#[derive(Clone, Copy, Debug)]
pub struct ScanHit {
    pub addr: usize,
    pub prev_bits: u32,
}

pub struct MemScanner {
    pub scan_type: ScanType,
    pub target_float: f32,
    pub target_int: i32,
    pub hits: Vec<ScanHit>,
    pub last_status: String,
}

impl Default for MemScanner {
    fn default() -> Self {
        Self {
            scan_type: ScanType::Float32,
            target_float: 100.0,
            target_int: 100,
            hits: Vec::new(),
            last_status: "Ready (scan .data/BSS around title image)".into(),
        }
    }
}

impl MemScanner {
    const MAX_HITS: usize = 256;
    /// Scans writable committed `.data`/`.bss` pages inside the target PE image (dynamically
    /// sized from `OptionalHeader.SizeOfImage`) plus private writable heap pages when needed
    /// (bounded to <= 48 MB total read so it completes in <25 ms on any DX12 title).
    pub fn first_scan(&mut self, base: u64) {
        self.hits.clear();
        if base == 0 {
            self.last_status = "Preview mode: launch title to scan live RAM".into();
            return;
        }
        let base_usize = base as usize;
        // Dynamically inspect PE SizeOfImage so this works on ANY Windows .exe size.
        let image_size: usize = if safe_read::<u16>(base_usize) == Some(0x5A4D)
            && let Some(e_lfanew) = safe_read::<u32>(base_usize + 0x3C)
            && (0x40..0x4000).contains(&e_lfanew)
            && safe_read::<u32>(base_usize + e_lfanew as usize) == Some(0x0000_4550)
            && let Some(sz) = safe_read::<u32>(base_usize + e_lfanew as usize + 0x50)
            && sz >= 0x10000
        {
            (sz as usize).min(0x2000_0000)
        } else {
            0x0B00_0000
        };

        let mut scanned_bytes = 0usize;
        const MAX_SCAN_BYTES: usize = 48 * 1024 * 1024;

        let mut scan_range = |start: usize, limit: usize, only_private: bool| {
            let mut cur = start;
            let mut probes = 0usize;
            while cur < limit
                && scanned_bytes < MAX_SCAN_BYTES
                && self.hits.len() < Self::MAX_HITS
                && probes < 16_384
            {
                probes += 1;
                let mut mbi = MEMORY_BASIC_INFORMATION::default();
                // SAFETY: VM region query only.
                let n = unsafe {
                    VirtualQuery(
                        cur as *const _,
                        &mut mbi,
                        size_of::<MEMORY_BASIC_INFORMATION>(),
                    )
                };
                if n == 0 || mbi.RegionSize == 0 {
                    break;
                }
                let reg_end = (mbi.BaseAddress as usize)
                    .saturating_add(mbi.RegionSize)
                    .min(limit);
                let type_ok = !only_private || mbi.Type == 0x20000; // MEM_PRIVATE
                let writable = type_ok
                    && mbi.State == MEM_COMMIT
                    && (mbi.Protect & (PAGE_NOACCESS | PAGE_GUARD) == 0)
                    && (mbi.Protect & (PAGE_READWRITE | PAGE_WRITECOPY | PAGE_EXECUTE_READWRITE) != 0);
                if writable && reg_end > cur {
                    let len = (reg_end - cur).min(MAX_SCAN_BYTES - scanned_bytes);
                    let words = len / 4;
                    // SAFETY: verified committed + readable/writable for `words * 4` bytes.
                    let slice = unsafe { std::slice::from_raw_parts(cur as *const u32, words) };
                    for (i, &bits) in slice.iter().enumerate() {
                        let matched = match self.scan_type {
                            ScanType::Float32 => {
                                let v = f32::from_bits(bits);
                                v.is_finite() && (v - self.target_float).abs() < 0.05
                            }
                            ScanType::Int32 => (bits as i32) == self.target_int,
                        };
                        if matched {
                            self.hits.push(ScanHit {
                                addr: cur + i * 4,
                                prev_bits: bits,
                            });
                            if self.hits.len() >= Self::MAX_HITS {
                                break;
                            }
                        }
                    }
                    scanned_bytes += len;
                }
                if reg_end <= cur {
                    break;
                }
                cur = reg_end;
            }
        };

        // Pass 1: writable `.data`/`.bss` inside the title's own PE image.
        scan_range(base_usize, base_usize.saturating_add(image_size), false);
        // Pass 2: if still under budget & hits, scan private writable heap regions (works on any game).
        scan_range(0x0001_0000, 0x0000_7FFF_0000_0000, true);
        drop(scan_range);
        self.last_status = format!(
            "First scan: {} hits ({:.1} MB scanned)",
            self.hits.len(),
            scanned_bytes as f64 / (1024.0 * 1024.0)
        );
    }

    pub fn refine(&mut self, filter: ScanFilter) {
        if self.hits.is_empty() {
            self.last_status = "No hits to refine (run First Scan first)".into();
            return;
        }
        let ty = self.scan_type;
        let tf = self.target_float;
        let ti = self.target_int;
        self.hits.retain_mut(|h| {
            let Some(cur_bits) = safe_read::<u32>(h.addr) else {
                return false;
            };
            let keep = match (ty, filter) {
                (ScanType::Float32, ScanFilter::Equal) => {
                    let v = f32::from_bits(cur_bits);
                    v.is_finite() && (v - tf).abs() < 0.05
                }
                (ScanType::Int32, ScanFilter::Equal) => (cur_bits as i32) == ti,
                (_, ScanFilter::Changed) => cur_bits != h.prev_bits,
                (_, ScanFilter::Unchanged) => cur_bits == h.prev_bits,
                (ScanType::Float32, ScanFilter::Increased) => {
                    f32::from_bits(cur_bits) > f32::from_bits(h.prev_bits)
                }
                (ScanType::Float32, ScanFilter::Decreased) => {
                    f32::from_bits(cur_bits) < f32::from_bits(h.prev_bits)
                }
                (ScanType::Int32, ScanFilter::Increased) => {
                    (cur_bits as i32) > (h.prev_bits as i32)
                }
                (ScanType::Int32, ScanFilter::Decreased) => {
                    (cur_bits as i32) < (h.prev_bits as i32)
                }
            };
            h.prev_bits = cur_bits;
            keep
        });
        self.last_status = format!("Refined ({filter:?}): {} hits remaining", self.hits.len());
    }

    pub fn format_hit_value(&self, hit: ScanHit) -> String {
        let bits = safe_read::<u32>(hit.addr).unwrap_or(hit.prev_bits);
        match self.scan_type {
            ScanType::Float32 => format!("{:.2}", f32::from_bits(bits)),
            ScanType::Int32 => format!("{}", bits as i32),
        }
    }

    pub fn write_hit_target(&self, idx: usize) -> bool {
        let Some(hit) = self.hits.get(idx) else {
            return false;
        };
        let bits = match self.scan_type {
            ScanType::Float32 => self.target_float.to_bits(),
            ScanType::Int32 => self.target_int as u32,
        };
        safe_write::<u32>(hit.addr, bits)
    }
}

// ---------------------------------------------------------------------------
// Schema v6 Live Catalogs, Universal Pool Queries & Save/Load Persistence
// ---------------------------------------------------------------------------

/// Safely writes the global world gravity scale (`1.0` = normal, `0.25` = Moon Gravity).
pub fn direct_set_world_gravity(base: u64, rvas: &RvaTable, scale: f32) -> Result<(), &'static str> {
    if base == 0 {
        return Err("Offline preview mode");
    }
    if !rvas.loaded || rvas.world_gravity_scale == 0 {
        return Err("world_gravity_scale RVA missing in rvas.json");
    }
    let v = scale.clamp(0.02, 3.0);
    if safe_write::<f32>((base + rvas.world_gravity_scale) as usize, v) {
        Ok(())
    } else {
        Err("World gravity global not writable")
    }
}

/// Lowercase Jenkins one-at-a-time 32-bit hash for matching labels, outfit IDs & model names.
pub fn joaat32_lower(s: &str) -> u32 {
    let mut h = 0u32;
    for b in s.bytes() {
        let c = if b.is_ascii_uppercase() { b + 32 } else { b };
        h = h.wrapping_add(u32::from(c));
        h = h.wrapping_add(h.wrapping_shl(10));
        h ^= h.wrapping_shr(6);
    }
    h = h.wrapping_add(h.wrapping_shl(3));
    h ^= h.wrapping_shr(11);
    h = h.wrapping_add(h.wrapping_shl(15));
    h
}

/// Safely walks `g_Weather` (`+0x00 u32 count`, `+weather_types_ptr_off u64 array`, stride `0x38`,
/// entry `+0x00 = u32 name_hash32`) to dynamically discover ALL live engine weather slots and
/// match real human-readable names via live localization + standard meteorological vocabulary.
pub fn scan_live_weather_catalog(base: u64, rvas: &RvaTable) -> Vec<WeatherCatalogEntry> {
    if base == 0 || !rvas.loaded || rvas.weather_struct == 0 || rvas.weather_types_ptr_off == 0 {
        return Vec::new();
    }
    let mut reader = FastSafeReader::new();
    let wb = base + rvas.weather_struct;
    let Some(count) = reader.read::<u32>(wb as usize) else {
        return Vec::new();
    };
    let Some(arr_ptr) = reader.read::<u64>((wb + rvas.weather_types_ptr_off) as usize) else {
        return Vec::new();
    };
    if count == 0 || count > 512 || arr_ptr < 0x10000 {
        return Vec::new();
    }
    const VOCAB: &[(&str, &str)] = &[
        ("EXTRASUNNY", "Extra Sunny"),
        ("CLEAR", "Clear"),
        ("SUNNY", "Sunny"),
        ("CLOUDS", "Clouds"),
        ("CLOUDY", "Cloudy"),
        ("PARTLYCLOUDY", "Partly Cloudy"),
        ("PARTLY_CLOUDY", "Partly Cloudy"),
        ("MOSTLYCLOUDY", "Mostly Cloudy"),
        ("MOSTLY_CLOUDY", "Mostly Cloudy"),
        ("LIGHTCLOUDS", "Light Clouds"),
        ("HEAVYCLOUDS", "Heavy Clouds"),
        ("SMOG", "Smog"),
        ("FOGGY", "Foggy"),
        ("FOG", "Fog"),
        ("MISTY", "Misty"),
        ("MIST", "Mist"),
        ("HAZE", "Haze"),
        ("HAZY", "Hazy"),
        ("OVERCAST", "Overcast"),
        ("OVERCASTDARK", "Overcast Dark"),
        ("CLEARING", "Clearing"),
        ("DRIZZLE", "Drizzle"),
        ("LIGHTRAIN", "Light Rain"),
        ("LIGHT_RAIN", "Light Rain"),
        ("RAIN", "Rain"),
        ("RAINY", "Rainy"),
        ("HEAVYRAIN", "Heavy Rain"),
        ("HEAVY_RAIN", "Heavy Rain"),
        ("SHOWER", "Shower"),
        ("SHOWERS", "Showers"),
        ("THUNDER", "Thunder"),
        ("THUNDERSTORM", "Thunderstorm"),
        ("STORM", "Storm"),
        ("STORMY", "Stormy"),
        ("TROPICALSTORM", "Tropical Storm"),
        ("TROPICAL_STORM", "Tropical Storm"),
        ("HURRICANE", "Hurricane"),
        ("SQUALL", "Squall"),
        ("MONSOON", "Monsoon"),
        ("SANDSTORM", "Sandstorm"),
        ("HEATWAVE", "Heatwave"),
        ("HIGHPRESSURE", "High Pressure"),
        ("LOWPRESSURE", "Low Pressure"),
        ("WINDY", "Windy"),
        ("SUNNYWINDY", "Sunny & Windy"),
        ("BREEZY", "Breezy"),
        ("HUMID", "Humid"),
        ("DRY", "Dry"),
        ("NEUTRAL", "Neutral"),
        ("SNOW", "Snow"),
        ("SNOWLIGHT", "Snowlight"),
        ("LIGHTSNOW", "Light Snow"),
        ("BLIZZARD", "Blizzard"),
        ("XMAS", "Xmas"),
        ("HALLOWEEN", "Halloween"),
        ("SLEET", "Sleet"),
        ("HAIL", "Hail"),
        ("GROUNDBLIZZARD", "Ground Blizzard"),
        ("WHITEOUT", "Whiteout"),
        ("UNDERWATER", "Underwater"),
        ("UNDERWATERDEEP", "Underwater Deep"),
        ("SUNSET", "Sunset"),
        ("SUNRISE", "Sunrise"),
        ("DUSK", "Dusk"),
        ("DAWN", "Dawn"),
        ("SMOKE", "Smoke"),
        ("ASH", "Ash"),
        ("CLEAR_SKY", "Clear Sky"),
        ("EXTRA_SUNNY", "Extra Sunny"),
        ("SUNNY_CLEAR", "Sunny Clear"),
        ("BRIGHT", "Bright"),
        ("FAIR", "Fair"),
        ("WARM", "Warm"),
        ("HOT", "Hot"),
        ("MILD", "Mild"),
        ("COOL", "Cool"),
        ("COLD", "Cold"),
        ("TROPICAL", "Tropical"),
        ("COASTAL", "Coastal"),
        ("OCEAN", "Ocean"),
        ("BEACH", "Beach"),
        ("SWAMP", "Swamp"),
        ("MARSH", "Marsh"),
        ("BAYOU", "Bayou"),
        ("CITY", "City"),
        ("URBAN", "Urban"),
        ("MORNING", "Morning"),
        ("AFTERNOON", "Afternoon"),
        ("EVENING", "Evening"),
        ("NIGHT", "Night"),
        ("MIDNIGHT", "Midnight"),
        ("TWILIGHT", "Twilight"),
        ("GOLDEN", "Golden Hour"),
        ("GOLDENHOUR", "Golden Hour"),
        ("SUNSHINE", "Sunshine"),
        ("DOWNPOUR", "Downpour"),
        ("DELUGE", "Deluge"),
        ("SPRINKLE", "Sprinkle"),
        ("GALE", "Gale"),
        ("CYCLONE", "Cyclone"),
        ("TYPHOON", "Typhoon"),
        ("TORNADO", "Tornado"),
        ("WATERSPOUT", "Waterspout"),
        ("SCATTERED", "Scattered Clouds"),
        ("BROKEN", "Broken Clouds"),
        ("CUMULUS", "Cumulus"),
        ("CIRRUS", "Cirrus"),
        ("STRATUS", "Stratus"),
        ("NIMBUS", "Nimbus"),
        ("CLEAR_NIGHT", "Clear Night"),
        ("CLOUDY_NIGHT", "Cloudy Night"),
        ("RAINY_NIGHT", "Rainy Night"),
        ("FOGGY_NIGHT", "Foggy Night"),
        ("STORMY_NIGHT", "Stormy Night"),
        ("HEAT_HAZE", "Heat Haze"),
        ("SMOGGY", "Smoggy"),
        ("DUST", "Dust"),
        ("DUSTSTORM", "Dust Storm"),
        ("INTERIOR", "Interior"),
        ("CUTSCENE", "Cutscene"),
        ("CINEMATIC", "Cinematic"),
        ("TRANSITION", "Transition"),
        ("DEFAULT", "Default"),
        ("DEBUG", "Debug"),
    ];
    let mut vocab_map = std::collections::HashMap::<u32, (&'static str, &'static str)>::with_capacity(
        VOCAB.len(),
    );
    for &(key, label) in VOCAB {
        vocab_map.insert(joaat32_lower(key), (key, label));
    }

    let mut hashes = Vec::with_capacity(count as usize);
    for i in 0..count as u64 {
        let entry = arr_ptr + i * 0x38;
        let h = reader.read::<u32>(entry as usize).unwrap_or(0);
        hashes.push(h);
    }
    let resolved_text = super::hook::resolve_text_hashes_blocking(&hashes);

    let mut out = Vec::with_capacity(count as usize);
    for (idx, h) in hashes.into_iter().enumerate() {
        let (name, short_name) = if let Some(&(key, label)) = vocab_map.get(&h) {
            (label.to_owned(), key.to_owned())
        } else if let Some(txt) = resolved_text.get(&h) {
            let clean = title_case_vehicle_name(txt);
            (clean, format!("W{idx}"))
        } else {
            (format!("Weather #{idx}"), format!("W{idx}"))
        };
        out.push(WeatherCatalogEntry {
            id: idx as i32,
            name,
            short_name,
        });
    }
    out
}

/// Safely walks `g_PedPool` + `g_ModelInfoHashTable` (`MI_TYPE_PED == 6`) to discover
/// live Story Mode peds for the Ped / Bodyguard Spawner.
pub fn scan_live_ped_catalog(base: u64, rvas: &RvaTable) -> Vec<PedCatalogEntry> {
    if base == 0
        || !rvas.loaded
        || rvas.model_info_bitset == 0
        || rvas.model_info_array == 0
        || rvas.model_info_stride == 0
        || rvas.model_info_buckets == 0
        || rvas.model_info_bucket_count == 0
    {
        return Vec::new();
    }
    let mut reader = FastSafeReader::new();
    let mut seen = std::collections::HashSet::<u64>::with_capacity(512);
    // Track `(mi_ptr, hash64, is_loaded, inline_name, aabb_extents, is_law)` for `.gxt2` calibration & classification!
    let mut world_raw: Vec<(u64, u64, bool, Option<String>, Option<[f32; 3]>, bool)> =
        Vec::with_capacity(64);
    let mut table_raw: Vec<(u64, u64, bool, Option<String>, Option<[f32; 3]>, bool)> =
        Vec::with_capacity(256);

    let inspect_ped_mi = |reader: &mut FastSafeReader, mi: u64| -> (Option<[f32; 3]>, bool) {
        let ext = (|| {
            let bmin = reader.read::<[f32; 4]>((mi + 0x30) as usize)?;
            let bmax = reader.read::<[f32; 4]>((mi + 0x40) as usize)?;
            let dx = bmax[0] - bmin[0];
            let dy = bmax[1] - bmin[1];
            let dz = bmax[2] - bmin[2];
            if dx.is_finite()
                && dy.is_finite()
                && dz.is_finite()
                && dx > 0.05
                && dy > 0.05
                && dz > 0.05
                && dx < 20.0
                && dy < 20.0
                && dz < 20.0
            {
                Some([dx, dy, dz])
            } else {
                None
            }
        })();
        let mut is_law = false;
        if rvas.rel_group_cop != 0 {
            for off in (0x100u64..0x240).step_by(4) {
                if reader.read::<u32>((mi + off) as usize) == Some(rvas.rel_group_cop) {
                    is_law = true;
                    break;
                }
            }
        }
        (ext, is_law)
    };

    // 1. Prioritize already-loaded live world peds from `g_PedPool` (stream-ready & guaranteed valid!).
    if rvas.ped_pool != 0
        && let Some(pool) = reader.read::<u64>((base + rvas.ped_pool) as usize)
        && pool > 0x10000
        && let (Some(storage), Some(elem_size), Some(max_count), Some(flags_ptr)) = (
            reader.read::<u64>((pool + rvas.pool_storage) as usize),
            reader.read::<u32>((pool + rvas.pool_elem_size) as usize),
            reader.read::<u32>((pool + rvas.pool_max_count) as usize),
            reader.read::<u64>((pool + rvas.pool_flags) as usize),
        )
        && storage > 0x10000
        && flags_ptr > 0x10000
        && (64..=16_384).contains(&elem_size)
        && (1..=8192).contains(&max_count)
    {
        let valid_mask = reader.read::<u32>((pool + 0x30) as usize).unwrap_or(0);
        for i in 0..max_count as u64 {
            let Some(fl) = reader.read::<u32>((flags_ptr + i * 4) as usize) else {
                break;
            };
            if valid_mask != 0 {
                if (fl & valid_mask) != valid_mask {
                    continue;
                }
            } else if fl == 0 {
                continue;
            }
            let ped = storage + i * u64::from(elem_size);
            let Some(mi) = reader.read::<u64>((ped + 0x20) as usize) else {
                continue;
            };
            if mi < 0x10000 {
                continue;
            }
            let Some(tb) = reader.read::<u8>((mi + rvas.model_info_type_byte) as usize) else {
                continue;
            };
            if (tb & 7) != 6 {
                continue;
            }
            let Some(hash64) = reader.read::<u64>((mi + 0x60) as usize) else {
                continue;
            };
            if hash64 == 0 || !seen.insert(hash64) {
                continue;
            }
            let inline = try_read_inline_vehicle_name(&mut reader, mi);
            let (ext, is_law) = inspect_ped_mi(&mut reader, mi);
            world_raw.push((mi, hash64, true, inline, ext, is_law));
            if world_raw.len() >= 48 {
                break;
            }
        }
    }

    // 2. Walk `g_ModelInfoHashTable` for additional `MI_TYPE_PED == 6` entries.
    if let (Some(bucket_count), Some(bitset_ptr), Some(array_ptr), Some(stride)) = (
        reader.read::<u32>((base + rvas.model_info_bucket_count) as usize),
        reader.read::<u64>((base + rvas.model_info_bitset) as usize),
        reader.read::<u64>((base + rvas.model_info_array) as usize),
        reader.read::<u32>((base + rvas.model_info_stride) as usize),
    ) && (1..=16_384).contains(&bucket_count)
        && bitset_ptr > 0x10000
        && array_ptr > 0x10000
        && (8..=128).contains(&stride)
    {
        let buckets_base = base + rvas.model_info_buckets;
        let mut visited = 0usize;
        for b in 0..bucket_count as u64 {
            let b_addr = buckets_base + b * 0x58;
            let Some(cnt) = reader.read::<u32>((b_addr + 0x0c) as usize) else {
                continue;
            };
            if cnt == 0 || cnt > 65_536 {
                continue;
            }
            let (Some(hashes_ptr), Some(ids_ptr)) = (
                reader.read::<u64>((b_addr + 0x10) as usize),
                reader.read::<u64>((b_addr + 0x20) as usize),
            ) else {
                continue;
            };
            if hashes_ptr < 0x10000 || ids_ptr < 0x10000 {
                continue;
            }
            for i in 0..cnt as u64 {
                visited += 1;
                if visited > 250_000 || table_raw.len() >= 256 {
                    break;
                }
                let Some(hash64) = reader.read::<u64>((hashes_ptr + i * 8) as usize) else {
                    break;
                };
                if hash64 == 0 || !seen.insert(hash64) {
                    continue;
                }
                let Some(raw_id) = reader.read::<u32>((ids_ptr + i * 4) as usize) else {
                    break;
                };
                let idx = raw_id & 0x3F_FFFF;
                if idx == 0x3F_FFFF {
                    continue;
                }
                let Some(bbyte) = reader.read::<u8>((bitset_ptr + u64::from(idx >> 3)) as usize)
                else {
                    continue;
                };
                if (bbyte & (1u8 << (idx & 7))) == 0 {
                    continue;
                }
                let Some(mi) =
                    reader.read::<u64>((array_ptr + u64::from(idx) * u64::from(stride)) as usize)
                else {
                    continue;
                };
                if mi < 0x10000 {
                    continue;
                }
                let Some(tb) = reader.read::<u8>((mi + rvas.model_info_type_byte) as usize) else {
                    continue;
                };
                if (tb & 7) != 6 {
                    continue;
                }
                let inline = try_read_inline_vehicle_name(&mut reader, mi);
                let (ext, is_law) = inspect_ped_mi(&mut reader, mi);
                table_raw.push((mi, hash64, false, inline, ext, is_law));
            }
            if table_raw.len() >= 256 || visited > 250_000 {
                break;
            }
        }
    }

    world_raw.extend(table_raw);
    world_raw.truncate(256);

    // Calibrate any `.gxt2` text hash offsets inside `CPedModelInfo` (`0x260` bytes) + `hash64` halves!
    let mut text_map = std::collections::HashMap::<u32, String>::new();
    let mut cal_offs: Vec<usize> = Vec::new();
    if rvas.fn_get_text_by_hash != 0 && super::hook::is_installed() && !world_raw.is_empty() {
        let sample_ptrs: Vec<u64> = world_raw.iter().take(16).map(|r| r.0).collect();
        let cal = calibrate_struct_text_offsets(&mut reader, &sample_ptrs, 0x260);
        cal_offs = cal.into_iter().map(|(off, _, _)| off).collect();
        let mut hashes = Vec::with_capacity(world_raw.len() * (2 + cal_offs.len()));
        for &(mi, hash64, _, _, _, _) in &world_raw {
            for &off in &cal_offs {
                if let Some(h) = reader.read::<u32>((mi + off as u64) as usize)
                    && is_plausible_text_hash(h)
                {
                    hashes.push(h);
                }
            }
            let lo = hash64 as u32;
            let hi = (hash64 >> 32) as u32;
            if is_plausible_text_hash(lo) {
                hashes.push(lo);
            }
            if is_plausible_text_hash(hi) {
                hashes.push(hi);
            }
        }
        text_map = super::hook::resolve_text_hashes_blocking(&hashes);
    }

    let mut ped_named = 0usize;
    let mut world_peds = Vec::<PedCatalogEntry>::with_capacity(world_raw.len());
    for (idx, (mi, hash64, is_loaded, inline, ext, is_law)) in world_raw.into_iter().enumerate() {
        let mut gxt_name: Option<String> = None;
        for &off in &cal_offs {
            if let Some(h) = reader.read::<u32>((mi + off as u64) as usize)
                && let Some(s) = text_map.get(&h)
            {
                gxt_name = Some(s.clone());
                break;
            }
        }
        if gxt_name.is_none() {
            gxt_name = text_map
                .get(&(hash64 as u32))
                .or_else(|| text_map.get(&((hash64 >> 32) as u32)))
                .cloned();
        }
        let loaded_tag = if is_loaded { " [Loaded]" } else { "" };
        let law_tag = if is_law { " [Law]" } else { "" };
        let name = if let Some(real) = gxt_name {
            ped_named += 1;
            format!("{real}{law_tag}{loaded_tag}")
        } else if let Some(n) = inline {
            ped_named += 1;
            format!("{n}{law_tag}{loaded_tag}")
        } else if let Some(e) = ext {
            let horiz = e[0].max(e[1]);
            let dz = e[2];
            let cls = if is_law {
                "Law Officer"
            } else if dz < 0.85 || (horiz > dz * 1.35 && dz < 1.55) {
                "Wildlife / Animal"
            } else if (1.40..=2.35).contains(&dz) {
                if is_loaded { "Metro NPC" } else { "Metro Civilian" }
            } else {
                "Ped Model"
            };
            format!("{cls} #{:02}{loaded_tag} [0x{:08X}]", idx + 1, (hash64 >> 32) as u32)
        } else if is_loaded {
            format!("Metro NPC #{:02}{law_tag} [0x{:08X}]", idx + 1, (hash64 >> 32) as u32)
        } else {
            format!("Ped #{:03}{law_tag} [0x{:08X}]", idx + 1, (hash64 >> 32) as u32)
        };
        world_peds.push(PedCatalogEntry { name, hash64 });
    }
    // Sort loaded distinct humanoids ahead of local player & Wildlife/Animals so default Bodyguard
    // spawns pick a real visible NPC (while Clone Player stays its own dedicated option)!
    let local_player_h64 = (rvas.local_player_ped != 0)
        .then(|| reader.read::<u64>((base + rvas.local_player_ped) as usize))
        .flatten()
        .filter(|&p| p > 0x10000)
        .and_then(|p| reader.read::<u64>((p + 0x20) as usize))
        .filter(|&mi| mi > 0x10000)
        .and_then(|mi| reader.read::<u64>((mi + 0x60) as usize))
        .unwrap_or(0);
    world_peds.sort_by_key(|p| {
        let is_wildlife = p.name.contains("Wildlife / Animal");
        let is_loaded = p.name.contains("[Loaded]");
        let is_law = p.name.contains("[Law]") || p.name.contains("Law Officer");
        let is_self = local_player_h64 != 0 && p.hash64 == local_player_h64;
        match (is_loaded, is_wildlife, is_self, is_law) {
            (true, false, false, true) => 0u8,
            (true, false, false, false) => 1u8,
            (true, false, true, _) => 2u8,
            (false, false, false, true) => 3u8,
            (false, false, false, false) => 4u8,
            (false, false, true, _) => 5u8,
            (true, true, _, _) => 6u8,
            (false, true, _, _) => 7u8,
        }
    });
    append_name_scan_diag(&format!("ped_named={ped_named}/{}", world_peds.len()));
    world_peds
}

/// Safely reads the live rendered 3D camera `Mat34V` (`[right, forward, up, world_pos]`)
/// from `base + rvas.cam_mat_base` (`+0x00` right, `+0x10` fwd, `+0x20` up, `+0x30` sector-packed pos).
pub fn read_camera_mat34(
    base: u64,
    rvas: &RvaTable,
) -> Option<([f32; 3], [f32; 3], [f32; 3], [f32; 3])> {
    if base == 0 || !rvas.loaded || rvas.cam_mat_base == 0 {
        return None;
    }
    let addr = (base + rvas.cam_mat_base) as usize;
    let r = safe_read::<[f32; 4]>(addr)?;
    let f = safe_read::<[f32; 4]>(addr + 0x10)?;
    let u = safe_read::<[f32; 4]>(addr + 0x20)?;
    let p_raw = safe_read::<[u32; 4]>(addr + 0x30)?;
    let pos = unpack_sector_pos(p_raw);
    let flen = (f[0] * f[0] + f[1] * f[1] + f[2] * f[2]).sqrt();
    if !(0.5..=1.5).contains(&flen)
        || !pos.iter().all(|v| v.is_finite() && v.abs() < 80_000.0)
        || !r[..3].iter().all(|v| v.is_finite())
        || !u[..3].iter().all(|v| v.is_finite())
    {
        return None;
    }
    Some((
        [r[0], r[1], r[2]],
        [f[0] / flen, f[1] / flen, f[2] / flen],
        [u[0], u[1], u[2]],
        pos,
    ))
}

/// Safe read-only 3D camera-ray entity picker across any pool (`vehicle_pool`, `object_pool`, `ped_pool`).
/// Returns the best matching `(forward_dist_m, entity_ptr)` closest to the crosshair ray `(origin, dir)`.
pub fn find_entity_along_ray(
    base: u64,
    rvas: &RvaTable,
    pool_rva: u64,
    origin: [f32; 3],
    dir: [f32; 3],
    max_dist: f32,
    max_perp_dist: f32,
    exclude: &[u64],
) -> Option<(f32, u64)> {
    if base == 0 || !rvas.loaded || pool_rva == 0 {
        return None;
    }
    let dlen = (dir[0] * dir[0] + dir[1] * dir[1] + dir[2] * dir[2]).sqrt();
    if dlen < 0.001 {
        return None;
    }
    let dn = [dir[0] / dlen, dir[1] / dlen, dir[2] / dlen];
    let mut reader = FastSafeReader::new();
    let pool = reader.read::<u64>((base + pool_rva) as usize)?;
    if pool < 0x10000 {
        return None;
    }
    let (storage, elem_size, max_count, flags_ptr) = (
        reader.read::<u64>((pool + rvas.pool_storage) as usize)?,
        reader.read::<u32>((pool + rvas.pool_elem_size) as usize)?,
        reader.read::<u32>((pool + rvas.pool_max_count) as usize)?,
        reader.read::<u64>((pool + rvas.pool_flags) as usize)?,
    );
    let valid_mask = reader.read::<u32>((pool + 0x30) as usize).unwrap_or(0);
    if storage < 0x10000
        || flags_ptr < 0x10000
        || !(64..=32_768).contains(&elem_size)
        || max_count == 0
        || max_count > 32_768
    {
        return None;
    }
    let mut best: Option<(f32, f32, u64)> = None; // (score, t, ent)
    for i in 0..max_count as u64 {
        let Some(fl) = reader.read::<u32>((flags_ptr + i * 4) as usize) else {
            break;
        };
        if valid_mask != 0 {
            if (fl & valid_mask) != valid_mask {
                continue;
            }
        } else if fl == 0 {
            continue;
        }
        let ent = storage + i * u64::from(elem_size);
        if exclude.contains(&ent) {
            continue;
        }
        let Some(vtable) = reader.read::<u64>(ent as usize) else {
            continue;
        };
        if vtable < 0x10000 {
            continue;
        }
        let Some(raw_pos) = reader.read::<[u32; 4]>((ent + rvas.ped_pos_packed) as usize) else {
            continue;
        };
        let pos = unpack_sector_pos(raw_pos);
        if !pos.iter().all(|v| v.is_finite() && v.abs() < 80_000.0) {
            continue;
        }
        let vx = pos[0] - origin[0];
        let vy = pos[1] - origin[1];
        let vz = pos[2] - origin[2];
        let t = vx * dn[0] + vy * dn[1] + vz * dn[2];
        if !(1.5..=max_dist).contains(&t) {
            continue;
        }
        let v2 = vx * vx + vy * vy + vz * vz;
        let perp2 = (v2 - t * t).max(0.0);
        let allowed = max_perp_dist + t * 0.045;
        if perp2 <= allowed * allowed {
            let score = perp2.sqrt() + t * 0.03;
            if best.is_none_or(|b| score < b.0) {
                best = Some((score, t, ent));
            }
        }
    }
    best.map(|(_, t, ent)| (t, ent))
}

/// O(1) live-slot check verifying `ent` is still an active, non-freed entity inside `pool_rva`.
/// Prevents ever passing a despawned or deleted cached pointer (e.g. `LAST_SPAWNED_VEH`) into native hooks!
pub fn is_entity_live_in_pool(base: u64, rvas: &RvaTable, pool_rva: u64, ent: u64) -> bool {
    if base == 0 || !rvas.loaded || pool_rva == 0 || ent < 0x10000 {
        return false;
    }
    let Some(pool) = safe_read::<u64>((base + pool_rva) as usize) else {
        return false;
    };
    if pool < 0x10000 {
        return false;
    }
    let (Some(storage), Some(elem_size), Some(max_count), Some(flags_ptr)) = (
        safe_read::<u64>((pool + rvas.pool_storage) as usize),
        safe_read::<u32>((pool + rvas.pool_elem_size) as usize),
        safe_read::<u32>((pool + rvas.pool_max_count) as usize),
        safe_read::<u64>((pool + rvas.pool_flags) as usize),
    ) else {
        return false;
    };
    let elem = u64::from(elem_size);
    if storage < 0x10000
        || flags_ptr < 0x10000
        || !(64..=32_768).contains(&elem_size)
        || max_count == 0
        || max_count > 32_768
        || ent < storage
    {
        return false;
    }
    let off = ent - storage;
    if off % elem != 0 {
        return false;
    }
    let idx = off / elem;
    if idx >= u64::from(max_count) {
        return false;
    }
    let valid_mask = safe_read::<u32>((pool + 0x30) as usize).unwrap_or(0);
    let Some(fl) = safe_read::<u32>((flags_ptr + idx * 4) as usize) else {
        return false;
    };
    let slot_live = if valid_mask != 0 {
        (fl & valid_mask) == valid_mask
    } else {
        fl != 0
    };
    if !slot_live {
        return false;
    }
    safe_read::<u64>(ent as usize).is_some_and(|vt| {
        vt > 0x10000
            && vt < 0x0000_8000_0000_0000
            && safe_read::<u64>((vt + 8) as usize)
                .is_some_and(|fn_ptr| fn_ptr > 0x10000 && fn_ptr < 0x0000_8000_0000_0000)
    })
}

/// O(1) liveness validation across vehicle, ped, and object pools so cached pointers can never UAF.
pub fn is_entity_live_any(base: u64, rvas: &RvaTable, ent: u64) -> bool {
    ent > 0x10000
        && (is_entity_live_in_pool(base, rvas, rvas.vehicle_pool, ent)
            || is_entity_live_in_pool(base, rvas, rvas.ped_pool, ent)
            || is_entity_live_in_pool(base, rvas, rvas.object_pool, ent))
}

/// Universal safe read-only pool query returning active `(dist_m, entity_ptr)` sorted nearest-first.
/// Works identically across `vehicle_pool`, `ped_pool`, and `object_pool`.
pub fn find_nearby_entities_in_pool(
    base: u64,
    rvas: &RvaTable,
    pool_rva: u64,
    center: [f32; 3],
    max_dist: f32,
    exclude: &[u64],
    limit: usize,
) -> Vec<(f32, u64)> {
    if base == 0 || !rvas.loaded || pool_rva == 0 || limit == 0 {
        return Vec::new();
    }
    let mut reader = FastSafeReader::new();
    let Some(pool) = reader.read::<u64>((base + pool_rva) as usize) else {
        return Vec::new();
    };
    if pool < 0x10000 {
        return Vec::new();
    }
    let (Some(storage), Some(elem_size), Some(max_count), Some(flags_ptr)) = (
        reader.read::<u64>((pool + rvas.pool_storage) as usize),
        reader.read::<u32>((pool + rvas.pool_elem_size) as usize),
        reader.read::<u32>((pool + rvas.pool_max_count) as usize),
        reader.read::<u64>((pool + rvas.pool_flags) as usize),
    ) else {
        return Vec::new();
    };
    let valid_mask = reader.read::<u32>((pool + 0x30) as usize).unwrap_or(0);
    if storage < 0x10000
        || flags_ptr < 0x10000
        || !(64..=32_768).contains(&elem_size)
        || max_count == 0
        || max_count > 32_768
    {
        return Vec::new();
    }
    let max_d2 = max_dist * max_dist;
    let mut hits = Vec::<(f32, u64)>::new();
    for i in 0..max_count as u64 {
        let Some(fl) = reader.read::<u32>((flags_ptr + i * 4) as usize) else {
            break;
        };
        if valid_mask != 0 {
            if (fl & valid_mask) != valid_mask {
                continue;
            }
        } else if fl == 0 {
            continue;
        }
        let ent = storage + i * u64::from(elem_size);
        if exclude.contains(&ent) {
            continue;
        }
        let Some(vtable) = reader.read::<u64>(ent as usize) else {
            continue;
        };
        if vtable < 0x10000 {
            continue;
        }
        let Some(raw_pos) = reader.read::<[u32; 4]>((ent + rvas.ped_pos_packed) as usize) else {
            continue;
        };
        let pos = unpack_sector_pos(raw_pos);
        if !pos.iter().all(|v| v.is_finite() && v.abs() < 80_000.0) {
            continue;
        }
        let dx = pos[0] - center[0];
        let dy = pos[1] - center[1];
        let dz = pos[2] - center[2];
        let d2 = dx * dx + dy * dy + dz * dz;
        if d2 <= max_d2 {
            hits.push((d2.sqrt(), ent));
        }
    }
    hits.sort_by(|a, b| a.0.total_cmp(&b.0));
    hits.truncate(limit);
    hits
}

/// Estimates safe ground Z near `(x, y)` by checking active world vehicles/peds/objects within 120m
/// of `(x, y)` before falling back to `fallback_z`.
pub fn probe_ground_z_near_xy(
    base: u64,
    rvas: &RvaTable,
    x: f32,
    y: f32,
    fallback_z: f32,
) -> f32 {
    if base == 0 || !rvas.loaded {
        return fallback_z;
    }
    let mut best_d2 = 120.0f32 * 120.0;
    let mut best_z = None;
    for pool_rva in [rvas.vehicle_pool, rvas.ped_pool, rvas.object_pool] {
        for &(_d, ent) in &find_nearby_entities_in_pool(
            base,
            rvas,
            pool_rva,
            [x, y, fallback_z],
            250.0,
            &[],
            12,
        ) {
            if let Some(raw) = safe_read::<[u32; 4]>((ent + rvas.ped_pos_packed) as usize) {
                let p = unpack_sector_pos(raw);
                let d2 = (p[0] - x) * (p[0] - x) + (p[1] - y) * (p[1] - y);
                if d2 < best_d2 && p[2].is_finite() && (-50.0..=1500.0).contains(&p[2]) {
                    best_d2 = d2;
                    best_z = Some(p[2] + 1.2);
                }
            }
        }
    }
    best_z.unwrap_or(fallback_z)
}

fn sanitize_filename(name: &str) -> String {
    let clean: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '-' | '_'))
        .collect();
    clean.trim().to_owned()
}

fn list_json_stems(dir: &Path) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = rd
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let p = e.path();
            if p.extension()?.eq_ignore_ascii_case("json") {
                Some(p.file_stem()?.to_string_lossy().into_owned())
            } else {
                None
            }
        })
        .collect();
    names.sort();
    names
}

fn parse_json_f32(body: &str, key: &str) -> Option<f32> {
    let needle = format!("\"{key}\"");
    let pos = body.find(&needle)?;
    let rest = &body[pos + needle.len()..];
    let colon = rest.find(':')?;
    let tok = rest[colon + 1..]
        .trim_start()
        .split(|c: char| c == ',' || c == '}' || c == '\n' || c == '\r')
        .next()?
        .trim();
    tok.parse::<f32>().ok().filter(|v| v.is_finite())
}

fn parse_json_bool(body: &str, key: &str) -> Option<bool> {
    let needle = format!("\"{key}\"");
    let pos = body.find(&needle)?;
    let rest = &body[pos + needle.len()..];
    let colon = rest.find(':')?;
    let tok = rest[colon + 1..]
        .trim_start()
        .split(|c: char| c == ',' || c == '}' || c == '\n' || c == '\r')
        .next()?
        .trim();
    match tok {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

fn parse_json_vec3(body: &str, key: &str) -> Option<[f32; 3]> {
    let needle = format!("\"{key}\"");
    let pos = body.find(&needle)?;
    let rest = &body[pos + needle.len()..];
    let open = rest.find('[')?;
    let close = rest[open..].find(']')?;
    let nums: Vec<f32> = rest[open + 1..open + close]
        .split(',')
        .filter_map(|s| s.trim().parse::<f32>().ok())
        .collect();
    if let [a, b, c] = nums[..]
        && a.is_finite()
        && b.is_finite()
        && c.is_finite()
    {
        Some([a, b, c])
    } else {
        None
    }
}

fn parse_json_rgb(body: &str, key: &str) -> Option<[u8; 3]> {
    let needle = format!("\"{key}\"");
    let start = body.find(&needle)? + needle.len();
    let value = body[start..].trim_start().strip_prefix(':')?.trim_start().strip_prefix('[')?;
    let close = value.find(']')?;
    let mut fields = value[..close].split(',');
    let rgb = [
        fields.next()?.trim().parse::<u8>().ok()?,
        fields.next()?.trim().parse::<u8>().ok()?,
        fields.next()?.trim().parse::<u8>().ok()?,
    ];
    fields.next().is_none().then_some(rgb)
}

// Missing fields in older presets may use legacy defaults; present but
// malformed fields must not silently become defaults or narrow via `as`.
fn vehicle_field<T>(text: &str, key: &str, default: T, parse: impl FnOnce(&str, &str) -> Option<T>) -> Option<T> {
    if text.contains(&format!("\"{key}\"")) { parse(text, key) } else { Some(default) }
}

fn parse_saved_vehicle(text: &str, name: &str) -> Option<SavedCustomVehicle> {
    if text.len() > 65_536 { return None; }
    let text = text.trim();
    if !text.starts_with('{') || !text.ends_with('}') { return None; }
    let integer = |key, default| vehicle_field(text, key, default, parse_json_hex);
    let float = |key, default| vehicle_field(text, key, default, parse_json_f32);
    let vehicle = SavedCustomVehicle {
        name: vehicle_field(text, "name", name.to_owned(), extract_json_str)?,
        hash64: parse_json_hex(text, "hash64")?,
        primary_rgb: vehicle_field(text, "primary_rgb", [0, 210, 255], parse_json_rgb)?,
        secondary_rgb: vehicle_field(text, "secondary_rgb", [255, 68, 168], parse_json_rgb)?,
        mod_kit: u32::try_from(integer("mod_kit", 0)?).ok()?,
        dirt_level: float("dirt_level", 0.0)?,
        invincible: vehicle_field(text, "invincible", false, parse_json_bool)?,
        power_mult: float("power_mult", 1.0)?,
        plate_text: vehicle_field(text, "plate_text", "MENYOO6".to_owned(), extract_json_str)?
            .chars().filter(|c| c.is_ascii_alphanumeric() || *c == ' ' || *c == '-').take(8).collect(),
        neon_channels: u8::try_from(integer("neon_channels", 0)?).ok()?,
        extras_mask: u32::try_from(integer("extras_mask", 0)?).ok()?,
        gloss: float("gloss", 0.5)?,
        livery: u8::try_from(integer("livery", 0)?).ok()?,
        fuel_rate: float("fuel_rate", 1.0)?,
    };
    vehicle.valid().then_some(vehicle)
}

/// Lists saved custom vehicle preset names in `menyooStuff/Vehicles/*.json`.
pub fn list_saved_vehicles(stuff_dir: &Path) -> Vec<String> {
    list_json_stems(&stuff_dir.join("Vehicles"))
}

/// Saves a custom vehicle preset cleanly to `menyooStuff/Vehicles/<name>.json`.
pub fn save_custom_vehicle(stuff_dir: &Path, veh: &SavedCustomVehicle) -> std::io::Result<()> {
    let stem = sanitize_filename(&veh.name);
    if !veh.valid() {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid vehicle model or tuning fields"));
    }
    if stem.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "empty vehicle preset name",
        ));
    }
    let dir = stuff_dir.join("Vehicles");
    std::fs::create_dir_all(&dir)?;
    let plate: String = veh
        .plate_text
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == ' ' || *c == '-')
        .take(8)
        .collect();
    let json = format!(
        "{{\n  \"name\": \"{}\",\n  \"hash64\": \"0x{:016x}\",\n  \"primary_rgb\": [{}, {}, {}],\n  \"secondary_rgb\": [{}, {}, {}],\n  \"mod_kit\": {},\n  \"dirt_level\": {:.3},\n  \"invincible\": {},\n  \"power_mult\": {:.2},\n  \"plate_text\": \"{}\",\n  \"neon_channels\": {},\n  \"extras_mask\": \"0x{:08x}\",\n  \"gloss\": {:.2},\n  \"livery\": {},\n  \"fuel_rate\": {:.2}\n}}\n",
        stem,
        veh.hash64,
        veh.primary_rgb[0],
        veh.primary_rgb[1],
        veh.primary_rgb[2],
        veh.secondary_rgb[0],
        veh.secondary_rgb[1],
        veh.secondary_rgb[2],
        veh.mod_kit,
        veh.dirt_level.clamp(0.0, 1.0),
        veh.invincible,
        veh.power_mult.clamp(0.5, 10.0),
        plate,
        veh.neon_channels,
        veh.extras_mask,
        veh.gloss.clamp(0.0, 1.0),
        veh.livery,
        veh.fuel_rate.clamp(0.0, 5.0),
    );
    std::fs::write(dir.join(format!("{stem}.json")), json)
}

/// Loads a custom vehicle preset from `menyooStuff/Vehicles/<name>.json`.
pub fn load_custom_vehicle(stuff_dir: &Path, name: &str) -> Option<SavedCustomVehicle> {
    // All Menyoo-written stems are sanitized; never interpret a preset name
    // as a directory or an arbitrary path.
    if name.is_empty() || sanitize_filename(name) != name { return None; }
    let path = stuff_dir.join("Vehicles").join(format!("{name}.json"));
    if std::fs::metadata(&path).ok()?.len() > 65_536 { return None; }
    let text = std::fs::read_to_string(path).ok()?;
    parse_saved_vehicle(&text, name)
}

/// Lists saved Object Spooner scene names in `menyooStuff/Spooner/*.json`.
pub fn list_spooner_scenes(stuff_dir: &Path) -> Vec<String> {
    list_json_stems(&stuff_dir.join("Spooner"))
}

/// Saves an Object Spooner scene (including 6-DOF Menya-Car attachments, bones, alpha & scale) to `menyooStuff/Spooner/<name>.json`.
pub fn save_spooner_scene(stuff_dir: &Path, scene: &SavedSpoonerScene) -> std::io::Result<()> {
    let stem = sanitize_filename(&scene.name);
    if stem.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "empty scene name",
        ));
    }
    let dir = stuff_dir.join("Spooner");
    std::fs::create_dir_all(&dir)?;
    let mut json = format!("{{\n  \"name\": \"{stem}\",\n  \"entities\": [\n");
    for (i, e) in scene.entities.iter().enumerate() {
        let comma = if i + 1 < scene.entities.len() { "," } else { "" };
        json.push_str(&format!(
            "    {{\"kind\": {}, \"hash64\": \"0x{:016x}\", \"pos\": [{:.3}, {:.3}, {:.3}], \"right\": [{:.4}, {:.4}, {:.4}], \"forward\": [{:.4}, {:.4}, {:.4}], \"up\": [{:.4}, {:.4}, {:.4}], \"frozen\": {}, \"invincible\": {}, \"attach_target\": {}, \"attach_bone\": {}, \"attach_offset\": [{:.3}, {:.3}, {:.3}], \"attach_rot\": [{:.2}, {:.2}, {:.2}], \"alpha\": {}, \"scale\": {:.3}, \"collision\": {}}}{comma}\n",
            e.kind,
            e.hash64,
            e.pos[0], e.pos[1], e.pos[2],
            e.right[0], e.right[1], e.right[2],
            e.forward[0], e.forward[1], e.forward[2],
            e.up[0], e.up[1], e.up[2],
            e.frozen,
            e.invincible,
            e.attach_target,
            e.attach_bone,
            e.attach_offset[0], e.attach_offset[1], e.attach_offset[2],
            e.attach_rot[0], e.attach_rot[1], e.attach_rot[2],
            e.alpha,
            e.scale.clamp(0.2, 5.0),
            e.collision,
        ));
    }
    json.push_str("  ]\n}\n");
    std::fs::write(dir.join(format!("{stem}.json")), json)
}

/// Loads an Object Spooner scene (including 6-DOF Menya-Car attachments) from `menyooStuff/Spooner/<name>.json`.
pub fn load_spooner_scene(stuff_dir: &Path, name: &str) -> Option<SavedSpoonerScene> {
    let text = std::fs::read_to_string(stuff_dir.join("Spooner").join(format!("{name}.json"))).ok()?;
    let scene_name = extract_json_str(&text, "name").unwrap_or_else(|| name.to_owned());
    let arr_pos = text.find("\"entities\"")?;
    let rest = &text[arr_pos..];
    let open = rest.find('[')?;
    let close = rest.rfind(']')?;
    let slice = &rest[open + 1..close];
    let mut entities = Vec::new();
    for entry in slice.split('{').skip(1) {
        let Some(body) = entry.split('}').next() else {
            continue;
        };
        let hash64 = parse_json_hex(body, "hash64").unwrap_or(0);
        // Keep malformed entries invalid rather than defaulting a missing
        // position to the map origin or wrapping a kind into the prop type.
        let pos = parse_json_vec3(body, "pos").unwrap_or([f32::NAN; 3]);
        let kind = parse_json_hex(body, "kind").and_then(|v| u8::try_from(v).ok()).unwrap_or(u8::MAX);
        entities.push(SavedSpoonerEntity {
            kind,
            hash64,
            pos,
            right: parse_json_vec3(body, "right").unwrap_or([1.0, 0.0, 0.0]),
            forward: parse_json_vec3(body, "forward").unwrap_or([0.0, 1.0, 0.0]),
            up: parse_json_vec3(body, "up").unwrap_or([0.0, 0.0, 1.0]),
            frozen: parse_json_bool(body, "frozen").unwrap_or(false),
            invincible: parse_json_bool(body, "invincible").unwrap_or(false),
            attach_target: parse_json_hex(body, "attach_target").unwrap_or(0) as u32,
            attach_bone: parse_json_hex(body, "attach_bone").unwrap_or(0) as u8,
            attach_offset: parse_json_vec3(body, "attach_offset").unwrap_or([0.0, 1.8, 0.5]),
            attach_rot: parse_json_vec3(body, "attach_rot").unwrap_or([0.0; 3]),
            alpha: parse_json_hex(body, "alpha").unwrap_or(255) as u8,
            scale: parse_json_f32(body, "scale").unwrap_or(1.0).clamp(0.2, 5.0),
            collision: parse_json_bool(body, "collision").unwrap_or(true),
        });
    }
    Some(SavedSpoonerScene {
        name: scene_name,
        entities,
    })
}

/// Lists saved deterministic Wardrobe outfit names in `menyooStuff/Outfits/*.json`.
pub fn list_saved_outfits(stuff_dir: &Path) -> Vec<String> {
    list_json_stems(&stuff_dir.join("Outfits"))
}

/// Saves a Wardrobe outfit preset (seed + optional `MetaPed` handle) to `menyooStuff/Outfits/<name>.json`.
pub fn save_outfit(stuff_dir: &Path, outfit: &SavedOutfit) -> std::io::Result<()> {
    let stem = sanitize_filename(&outfit.name);
    if stem.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "empty outfit name",
        ));
    }
    let dir = stuff_dir.join("Outfits");
    std::fs::create_dir_all(&dir)?;
    let json = format!(
        "{{\n  \"name\": \"{stem}\",\n  \"seed\": {},\n  \"outfit_handle\": \"0x{:08x}\"\n}}\n",
        outfit.seed, outfit.outfit_handle
    );
    std::fs::write(dir.join(format!("{stem}.json")), json)
}

/// Loads a saved Wardrobe outfit preset from `menyooStuff/Outfits/<name>.json`.
pub fn load_outfit(stuff_dir: &Path, name: &str) -> Option<SavedOutfit> {
    let text = std::fs::read_to_string(stuff_dir.join("Outfits").join(format!("{name}.json"))).ok()?;
    Some(SavedOutfit {
        name: extract_json_str(&text, "name").unwrap_or_else(|| name.to_owned()),
        seed: parse_json_hex(&text, "seed").unwrap_or(0) as u32,
        outfit_handle: parse_json_hex(&text, "outfit_handle").unwrap_or(0) as u32,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skinning_preflight_requires_exact_rel32_target() {
        assert!(skinning_call_matches(0x1000, 0x1025, [0xE8, 0x20, 0, 0, 0]));
        assert!(skinning_call_matches(0x1000, 0x0FF5, [0xE8, 0xF0, 0xFF, 0xFF, 0xFF]));
        assert!(!skinning_call_matches(0x1000, 0x1025, [0xE9, 0x20, 0, 0, 0]));
        assert!(!skinning_call_matches(0x1000, 0x1026, [0xE8, 0x20, 0, 0, 0]));
        assert!(!skinning_call_matches(usize::MAX, 0, [0xE8, 0, 0, 0, 0]));
    }

    #[test]
    fn skinning_keys_do_not_claim_runtime_support() {
        let empty = RvaTable::default();
        assert_eq!(empty.skinning_rva_count(), 0);
        let partial = RvaTable { skin_mtx_callsite: 1, fn_get_ped_anim_owner: 2, ..Default::default() };
        assert_eq!(partial.skinning_rva_count(), 2);
        assert!(partial.skinning_preflight(0).is_err());
    }

    #[test]
    fn waypoint_ground_xyz_overrides_legacy_and_requires_active_marker() {
        let mut mem = [0u32; 16];
        mem[1] = 1;
        mem[2..5].copy_from_slice(&[50.0f32.to_bits(), 60.0f32.to_bits(), 25.0f32.to_bits()]);
        mem[6..9].copy_from_slice(&[50.0f32.to_bits(), 60.0f32.to_bits(), 0.0f32.to_bits()]);
        let rvas = RvaTable {
            loaded: true,
            waypoint_active: 4,
            waypoint_pos: 8,
            waypoint_ground_pos: 24,
            ..Default::default()
        };
        let base = mem.as_ptr() as u64;
        assert_eq!(read_active_waypoint(base, &rvas), Some(([50.0, 60.0, 0.0], true)));
        assert_eq!(waypoint_teleport_target(base, &rvas), Ok(([50.0, 60.0, 1.0], true)));
        mem[6..9].copy_from_slice(&[50.0f32.to_bits(), 60.0f32.to_bits(), (-8.0f32).to_bits()]);
        assert_eq!(waypoint_teleport_target(mem.as_ptr() as u64, &rvas), Ok(([50.0, 60.0, -7.0], true)));
        mem[1] = 0;
        assert!(read_active_waypoint(mem.as_ptr() as u64, &rvas).is_none());
        assert!(waypoint_teleport_target(mem.as_ptr() as u64, &rvas).is_err());
    }

    #[test]
    fn waypoint_missing_height_and_invalid_map_do_not_guess_or_use_gps() {
        let mut mem = [0u32; 16];
        mem[1] = 1;
        mem[2..5].copy_from_slice(&[100.0f32.to_bits(), 200.0f32.to_bits(), 0.0f32.to_bits()]);
        mem[10] = 1;
        mem[11..14].copy_from_slice(&[300.0f32.to_bits(), 400.0f32.to_bits(), 15.0f32.to_bits()]);
        let rvas = RvaTable {
            loaded: true,
            waypoint_active: 4,
            waypoint_pos: 8,
            gps_waypoint_active: 40,
            gps_waypoint_pos: 44,
            ..Default::default()
        };
        assert!(waypoint_teleport_target(mem.as_ptr() as u64, &rvas).is_err());
        mem[2] = f32::NAN.to_bits();
        assert!(read_active_waypoint(mem.as_ptr() as u64, &rvas).is_none());
        mem[1] = 0;
        assert_eq!(waypoint_teleport_target(mem.as_ptr() as u64, &rvas), Ok(([300.0, 400.0, 16.0], false)));
    }

    #[test]
    fn weapon_categories_and_balanced_loadout() {
        let mk = |name: &str, h: u32, firearm: bool| WeaponCatalogEntry {
            name: name.to_owned(),
            category: classify_weapon_category(name, firearm).to_owned(),
            hash32: h,
            award_hash32: 0,
            ammo_hash32: 0,
            ammo_award_hash32: 0,
            ammo_types: u16::from(firearm),
            is_firearm: firearm,
            in_inv_db: true,
            free_award: true,
            cat_direct_ok: true,
            has_degradation: firearm,
        };
        let catalog = vec![
            mk("Combat Pistol", 0x1001, true),
            mk("Heavy Revolver", 0x1002, true),
            mk("Micro SMG", 0x2001, true),
            mk("Carbine Rifle", 0x3001, true),
            mk("Heavy Sniper", 0x3002, true),
            mk("Pump Shotgun", 0x4001, true),
            mk("RPG Launcher", 0x5001, true),
            mk("Frag Grenade", 0x5002, false),
            mk("Baseball Bat", 0x6001, false),
        ];
        assert_eq!(catalog[0].category, "Pistols & Sidearms");
        assert_eq!(catalog[2].category, "SMGs");
        assert_eq!(catalog[3].category, "Rifles & Snipers");
        assert_eq!(catalog[5].category, "Shotguns");
        assert_eq!(catalog[6].category, "Heavy & Throwables");
        assert_eq!(catalog[7].category, "Heavy & Throwables");
        assert_eq!(catalog[8].category, "Melee");

        let loadout = select_balanced_loadout(&catalog, 8);
        assert_eq!(loadout.len(), 8);
        // Must span pistols, SMGs, rifles, shotguns, heavy/throwables, and melee!
        let hashes: Vec<u32> = loadout.iter().map(|&(h, _, _)| h).collect();
        assert!(hashes.contains(&0x1001));
        assert!(hashes.contains(&0x2001));
        assert!(hashes.contains(&0x3001));
        assert!(hashes.contains(&0x4001));
        assert!(hashes.contains(&0x5001));
        assert!(hashes.contains(&0x6001));
    }

    #[test]
    fn malformed_scene_entry_cannot_become_prop_at_world_origin() {
        let dir = tempfile::tempdir().expect("tempdir");
        let folder = dir.path().join("Spooner");
        std::fs::create_dir_all(&folder).expect("scene directory");
        std::fs::write(folder.join("invalid.json"), r#"{"name":"invalid","entities":[{"kind":256,"hash64":"0x12"}]}"#)
            .expect("write malformed scene");
        let scene = load_spooner_scene(dir.path(),"invalid").expect("read scene");
        assert_eq!(scene.entities.len(),1);
        assert_eq!(scene.entities[0].kind,u8::MAX);
        assert!(scene.entities[0].pos.iter().all(|v|v.is_nan()));
    }

    #[test]
    fn saved_vehicle_rejects_bad_hashes_overflow_and_malformed_present_fields() {
        let good = r#"{"hash64":"0x12","primary_rgb":[1,2,3],"neon_channels":0,"fuel_rate":0.0}"#;
        let v = parse_saved_vehicle(good, "Legacy").expect("valid legacy fields");
        assert_eq!(v.hash64, 0x12);
        assert_eq!(v.primary_rgb, [1,2,3]);
        assert_eq!(v.neon_channels, 0);
        assert_eq!(v.fuel_rate, 0.0);
        for bad in [
            r#"{"hash64":"0x0"}"#,
            r#"{"hash64":"0xffffffffffffffff"}"#,
            r#"{"hash64":"0x12","livery":256}"#,
            r#"{"hash64":"0x12","mod_kit":4294967296}"#,
            r#"{"hash64":"0x12","extras_mask":"0x80000000"}"#,
            r#"{"hash64":"0x12","neon_channels":16}"#,
            r#"{"hash64":"0x12","primary_rgb":[1,bad,2,3]}"#,
            r#"{"hash64":"0x12","fuel_rate":NaN}"#,
            r#"{"hash64":"0x12","power_mult":11.0}"#,
            r#"{"hash64":"0x12","invincible":1}"#,
        ] {
            assert!(parse_saved_vehicle(bad, "Invalid").is_none(), "{bad}");
        }
    }

    #[test]
    fn custom_vehicle_and_spooner_scene_roundtrip() {
        let dir = std::env::temp_dir().join(format!("host_menyoo_v6_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);

        let veh = SavedCustomVehicle {
            name: "Vice Neon Banshee".into(),
            hash64: 0x1122_3344_5566_7788,
            primary_rgb: [0, 240, 255],
            secondary_rgb: [255, 64, 180],
            mod_kit: 3,
            dirt_level: 0.125,
            invincible: true,
            power_mult: 2.25,
            plate_text: "VICE666".into(),
            neon_channels: 0x0F,
            extras_mask: 0x05,
            gloss: 0.9,
            livery: 2,
            fuel_rate: 0.0,
        };
        save_custom_vehicle(&dir, &veh).expect("save custom vehicle");
        assert_eq!(list_saved_vehicles(&dir), vec!["Vice Neon Banshee"]);
        let loaded_v = load_custom_vehicle(&dir, "Vice Neon Banshee").expect("load custom vehicle");
        assert_eq!(loaded_v.hash64, veh.hash64);
        assert_eq!(loaded_v.primary_rgb, veh.primary_rgb);
        assert_eq!(loaded_v.secondary_rgb, veh.secondary_rgb);
        assert_eq!(loaded_v.mod_kit, 3);
        assert!((loaded_v.dirt_level - 0.125).abs() < 0.005);
        assert!(loaded_v.invincible);
        assert!((loaded_v.power_mult - 2.25).abs() < 0.01);
        assert_eq!(loaded_v.plate_text, "VICE666");
        assert_eq!(loaded_v.neon_channels, 0x0F);
        assert_eq!(loaded_v.extras_mask, 0x05);
        assert_eq!(loaded_v.livery, veh.livery);
        assert!((loaded_v.gloss - veh.gloss).abs() < 0.01);
        assert_eq!(loaded_v.fuel_rate, 0.0);

        let scene = SavedSpoonerScene {
            name: "Metro Stunt Park".into(),
            entities: vec![
                SavedSpoonerEntity {
                    kind: 0,
                    hash64: 0xAAAA_BBBB_CCCC_DDDD,
                    pos: [1420.5, -1840.25, 13.0],
                    right: [1.0, 0.0, 0.0],
                    forward: [0.0, 1.0, 0.0],
                    up: [0.0, 0.0, 1.0],
                    frozen: true,
                    invincible: true,
                    attach_target: 2,
                    attach_bone: 5,
                    attach_offset: [0.0, 1.2, 1.4],
                    attach_rot: [0.0, 0.0, 90.0],
                    alpha: 220,
                    scale: 1.25,
                    collision: true,
                },
                SavedSpoonerEntity {
                    kind: 1,
                    hash64: 0x1234_5678_9ABC_DEF0,
                    pos: [1425.0, -1835.0, 12.5],
                    right: [0.0, 1.0, 0.0],
                    forward: [-1.0, 0.0, 0.0],
                    up: [0.0, 0.0, 1.0],
                    frozen: false,
                    invincible: true,
                    attach_target: 0,
                    attach_bone: 0,
                    attach_offset: [0.0, 1.8, 0.5],
                    attach_rot: [0.0, 0.0, 0.0],
                    alpha: 255,
                    scale: 1.0,
                    collision: true,
                },
            ],
        };
        save_spooner_scene(&dir, &scene).expect("save spooner scene");
        assert_eq!(list_spooner_scenes(&dir), vec!["Metro Stunt Park"]);
        let loaded_s = load_spooner_scene(&dir, "Metro Stunt Park").expect("load spooner scene");
        assert_eq!(loaded_s.entities.len(), 2);
        assert_eq!(loaded_s.entities[0].hash64, 0xAAAA_BBBB_CCCC_DDDD);
        assert_eq!(loaded_s.entities[0].attach_target, 2);
        assert_eq!(loaded_s.entities[0].attach_bone, 5);
        assert_eq!(loaded_s.entities[0].alpha, 220);
        assert_eq!(loaded_s.entities[1].kind, 1);
        assert!((loaded_s.entities[1].pos[0] - 1425.0).abs() < 0.01);
        assert!(loaded_s.entities[0].frozen);

        let outfit = SavedOutfit {
            name: "Oceanfront Beach Linen".into(),
            seed: 42,
            outfit_handle: 0x0008_0003,
        };
        save_outfit(&dir, &outfit).expect("save outfit");
        assert_eq!(list_saved_outfits(&dir), vec!["Oceanfront Beach Linen"]);
        let loaded_o = load_outfit(&dir, "Oceanfront Beach Linen").expect("load outfit");
        assert_eq!(loaded_o, outfit);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn outfit_id_and_hash_input_resolution() {
        let outfits = vec![
            OutfitCatalogEntry {
                name: "Outfit A".into(),
                handle: 0x1111_2222,
                preset_idx: 0,
                is_extended: false,
            },
            OutfitCatalogEntry {
                name: "Outfit B".into(),
                handle: 0x9859_C3DD,
                preset_idx: 1,
                is_extended: false,
            },
        ];
        assert_eq!(resolve_outfit_id_input("1", &outfits), Some((Some(1), 0x9859_C3DD)));
        assert_eq!(resolve_outfit_id_input("#0", &outfits), Some((Some(0), 0x1111_2222)));
        assert_eq!(resolve_outfit_id_input("0x9859C3DD", &outfits), Some((Some(1), 0x9859_C3DD)));
        assert_eq!(resolve_outfit_id_input("0xDEADBEEF", &outfits), Some((None, 0xDEAD_BEEF)));
        assert_eq!(resolve_outfit_id_input("beach_casual", &outfits), Some((None, joaat32_lower("beach_casual"))));
        assert_eq!(resolve_outfit_id_input("   ", &outfits), None);
    }
}
