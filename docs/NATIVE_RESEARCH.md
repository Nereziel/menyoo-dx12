# Xbox Series native research

Selected 24 GTA VI script natives from [rage.tools @ 7ff7e0fe](https://github.com/ragetools/vi-natives/tree/7ff7e0fe131ff87fedc069024ea58b18fb07161b), **xboxsx-930 / Xbox Series 1.0.2.1**. 24 of these also occur in the PS5 table as combined by [NotHGM](https://github.com/NotHGM/gta6-hash-database/blob/ea9a3accf57b6d0ca52a8f68f98d449fc2be8635/data/natives/natives.tsv). Only Xbox handler RVAs are included in [the JSON catalog](../config/native_candidates.xboxsx-930.json). Cross-table agreement is not a game test.

Native hashes generally identify the same script function across platforms; RVAs, internal offsets and TLS may differ. The handler takes a native context rather than the C-like declaration below. GUID entities can use two 64-bit cells. See [runtime ABI research](https://github.com/RAGEngineer/GTAVI-Native-Database/blob/main/docs/RUNTIME_SETUP.md). Do not use these as direct fn_* RVAs. The experimental fitness bridge requires a matching build, handler hash and active script TLS.

## Integration blockers

- Keep the working waypoint teleport. Raycast and streaming require bounded asynchronous operations and cleanup.
- Spooner collision: read and restore original collision state for the same live entity; never substitute physical freeze for collision.
- Inventory: distinguish item-definition hash, short item ID, slot hash and instance GUID. Validate item and slot, acquire using a verified transaction, wait for the instance GUID, equip and verify. No unverified request struct.
- Fitness: slots 0..3 / 30..33 are paired bar-capacity attributes, not the Strength/Cardio/Focus level tracks. See the 2026-12-01 cross-platform evidence below. Temporary boosts, live meter fill, bar capacities and physique progression are separate systems.
- Vehicle spawning/AI: verify new GUID and streaming completion. Read/restore original state for persistent world toggles.

## Candidate armor asset names (PS5 save evidence only)

Verify the existence of these named assets in Xbox item data before using them. Source: [items.tsv](https://github.com/NotHGM/gta6-hash-database/blob/ea9a3accf57b6d0ca52a8f68f98d449fc2be8635/data/save/items.tsv), [slots.tsv](https://github.com/NotHGM/gta6-hash-database/blob/ea9a3accf57b6d0ca52a8f68f98d449fc2be8635/data/save/slots.tsv).

| Name | Hash | Source confidence |
|---|---|---|
| garment_s01_armortorsomilitary_mr1_000_001 | 0x63EEBFA8 | likely |
| garment_s01_armortorsomilitary_fr1_000_001 | 0xAA9DECEF | likely |
| slotid_wardrobe_armor_torso | 0x9FD13851 | likely |
| slotid_locker_armor_01 | 0x1D9BC810 | confirmed |
| currency_cash (item type) | 0x7C407083 | named |

## Selected Xbox natives

Cells = argument / return cells; confidence labels are upstream assessments. Typed signatures in the JSON file are attributed to rage.tools and, where used upstream, [modpapi/scripthook-vi](https://github.com/modpapi/scripthook-vi) ([CC BY 4.0](https://creativecommons.org/licenses/by/4.0/)).

| Feature | Native | Hash | Xbox handler RVA | Cells |
|---|---|---|---|---|
| Survival | [SET_PED_ARMOUR](https://github.com/ragetools/vi-natives/blob/7ff7e0fe131ff87fedc069024ea58b18fb07161b/natives/PED/SetPedArmour.md) | `0x344739AAF8F29535` | `0x04BD7A70` | 3/0 |
| Survival | [_GET_PED_TOTAL_ARMOUR](https://github.com/ragetools/vi-natives/blob/7ff7e0fe131ff87fedc069024ea58b18fb07161b/natives/PED/_GetPedTotalArmour.md) | `0x6FC6758E4241EB7C` | `0x04BCDA20` | 2/1 |
| Survival | [_SET_PLAYER_HEALTH_BOOST_ACTIVE](https://github.com/ragetools/vi-natives/blob/7ff7e0fe131ff87fedc069024ea58b18fb07161b/natives/PLAYER/_SetPlayerHealthBoostActive.md) | `0xB47AFE1F79A7F3AB` | `0x04507F50` | 4/0 |
| Survival | [_SET_PLAYER_STAMINA_BOOST_ACTIVE](https://github.com/ragetools/vi-natives/blob/7ff7e0fe131ff87fedc069024ea58b18fb07161b/natives/PLAYER/_SetPlayerStaminaBoostActive.md) | `0x5C7300FDB87C96D6` | `0x04508430` | 4/0 |
| Survival | [_SET_PLAYER_SPECIAL_ABILITY_BOOST_ACTIVE](https://github.com/ragetools/vi-natives/blob/7ff7e0fe131ff87fedc069024ea58b18fb07161b/natives/PLAYER/_SetPlayerSpecialAbilityBoostActive.md) | `0x21568C7116B0B85B` | `0x045082A0` | 4/0 |
| Survival | [_GET_PLAYER_SPECIAL_ABILITY_METER](https://github.com/ragetools/vi-natives/blob/7ff7e0fe131ff87fedc069024ea58b18fb07161b/natives/PLAYER/_GetPlayerSpecialAbilityMeter.md) | `0xCB46515410D66217` | `0x04501440` | 3/1 |
| Survival | [_SET_PLAYER_SPECIAL_ABILITY_METER](https://github.com/ragetools/vi-natives/blob/7ff7e0fe131ff87fedc069024ea58b18fb07161b/natives/PLAYER/_SetPlayerSpecialAbilityMeter.md) | `0x74C5D2DAF356C98E` | `0x04508320` | 4/0 |
| Fitness | [_GET_CHARACTER_STAT_VALUE](https://github.com/ragetools/vi-natives/blob/7ff7e0fe131ff87fedc069024ea58b18fb07161b/natives/PLAYER/_GetCharacterStatValue.md) | `0x5BEA2E0B99571F5A` | `0x04BF3C60` | 2/1 |
| Fitness | [_SET_CHARACTER_STAT_VALUE](https://github.com/ragetools/vi-natives/blob/7ff7e0fe131ff87fedc069024ea58b18fb07161b/natives/PLAYER/_SetCharacterStatValue.md) | `0xC9441974E6FA0BD7` | `0x04BF8730` | 3/0 |
| Fitness | [GET_ATTRIBUTE_RANK](https://github.com/ragetools/vi-natives/blob/7ff7e0fe131ff87fedc069024ea58b18fb07161b/natives/ATTRIBUTE/GetAttributeRank.md) | `0xD6FBF21F5B371DC1` | `0x04BF3BE0` | 3/1 |
| Fitness | [SET_ATTRIBUTE_BASE_RANK](https://github.com/ragetools/vi-natives/blob/7ff7e0fe131ff87fedc069024ea58b18fb07161b/natives/ATTRIBUTE/SetAttributeBaseRank.md) | `0xA2B82B1AA25ED1FD` | `0x04BF8600` | 4/0 |
| Inventory | [_INVENTORY_ADD_ITEM_BY_GUID](https://github.com/ragetools/vi-natives/blob/7ff7e0fe131ff87fedc069024ea58b18fb07161b/natives/INVENTORY/_InventoryAddItemByGuid.md) | `0x89A26B655BE4EE2C` | `0x03E89270` | 2/1 |
| Inventory | [_ADD_INVENTORY_ITEM_TO_PED](https://github.com/ragetools/vi-natives/blob/7ff7e0fe131ff87fedc069024ea58b18fb07161b/natives/INVENTORY/_AddInventoryItemToPed.md) | `0xCB938A84ADA7AA53` | `0x03E829C0` | 5/1 |
| Inventory | [_INVENTORY_EQUIP_ITEM_WITH_GUID](https://github.com/ragetools/vi-natives/blob/7ff7e0fe131ff87fedc069024ea58b18fb07161b/natives/INVENTORY/_InventoryEquipItemWithGuid.md) | `0x7AD89F2F8CBCEE1D` | `0x03E89DC0` | 4/1 |
| Spooner | [SET_ENTITY_COLLISION](https://github.com/ragetools/vi-natives/blob/7ff7e0fe131ff87fedc069024ea58b18fb07161b/natives/ENTITY/SetEntityCollision.md) | `0xF6BAC47309907DF6` | `0x03C134D0` | 5/0 |
| Spooner | [GET_ENTITY_COLLISION_DISABLED](https://github.com/ragetools/vi-natives/blob/7ff7e0fe131ff87fedc069024ea58b18fb07161b/natives/ENTITY/GetEntityCollisionDisabled.md) | `0xF0BA562555D0522C` | `0x03C09CA0` | 2/1 |
| Vehicles | [SET_VEHICLE_FIXED](https://github.com/ragetools/vi-natives/blob/7ff7e0fe131ff87fedc069024ea58b18fb07161b/natives/VEHICLE/SetVehicleFixed.md) | `0x562E51A9867EED7D` | `0x04A93300` | 2/0 |
| Vehicles | [_CREATE_VEHICLE_ASYNC](https://github.com/ragetools/vi-natives/blob/7ff7e0fe131ff87fedc069024ea58b18fb07161b/natives/VEHICLE/_CreateVehicleAsync.md) | `0xD726B338CE1546BF` | `0x04A801F0` | 8/1 |
| Weapons | [SET_PED_INFINITE_AMMO_CLIP](https://github.com/ragetools/vi-natives/blob/7ff7e0fe131ff87fedc069024ea58b18fb07161b/natives/WEAPON/SetPedInfiniteAmmoClip.md) | `0x494358BE0455E1F9` | `0x04A90C30` | 3/0 |
| Wanted | [CLEAR_PLAYER_WANTED_LEVEL](https://github.com/ragetools/vi-natives/blob/7ff7e0fe131ff87fedc069024ea58b18fb07161b/natives/PLAYER/ClearPlayerWantedLevel.md) | `0x6D738559B1B46693` | `0x03E83400` | 2/0 |
| World | [_IS_CLOCK_PAUSED](https://github.com/ragetools/vi-natives/blob/7ff7e0fe131ff87fedc069024ea58b18fb07161b/natives/CLOCK/_IsClockPaused.md) | `0xE140157F368C1995` | `0x03CD3E10` | 0/1 |
| World | [PAUSE_CLOCK](https://github.com/ragetools/vi-natives/blob/7ff7e0fe131ff87fedc069024ea58b18fb07161b/natives/CLOCK/PauseClock.md) | `0x6D40C881B2E5A6F3` | `0x03CD53C0` | 2/0 |
| Teleport | [START_SHAPE_TEST_LOS_PROBE](https://github.com/ragetools/vi-natives/blob/7ff7e0fe131ff87fedc069024ea58b18fb07161b/natives/SHAPETEST/StartShapeTestLosProbe.md) | `0xC22B06F181160A27` | `0x044631E0` | 8/1 |
| Teleport | [GET_SHAPE_TEST_RESULT](https://github.com/ragetools/vi-natives/blob/7ff7e0fe131ff87fedc069024ea58b18fb07161b/natives/SHAPETEST/GetShapeTestResult.md) | `0xAEF704E212175383` | `0x0445F390` | 6/1 |

## Validation

No additional runtime calls or game/save changes. This is a limited shortlist, not the full upstream database. All selected declarations contained required research fields.

## VIctory TLS update

The original RAGEngineer TLS holder signature does not survive the VIctory host's instruction rewriting in this environment. See the [ScriptHook VI Xbox VM profile](https://github.com/modpapi/scripthook-vi/blob/505c54aa90cecba32b4bcf3b325e5c89a20ca0d6/src/games/gta6/gta6_profile.cpp) and [VM context layout](https://github.com/modpapi/scripthook-vi/blob/505c54aa90cecba32b4bcf3b325e5c89a20ca0d6/src/core/native_context.h). Menyoo's updated experimental bridge checks title TLS +0x1478, the scope-leave TLS load (hardware or host thunk), and local story instance ownership before invocation; it also supplies the native return-cell count. See [Known issues](KNOWN_ISSUES.md#victory-tls-compatibility). No game tests yet.

## Follow-up research — 2026-12-01

Research only, not a new game-facing implementation. Target remains Xbox Scarlett 1.0.2.1 / PE 6AF783D4. User testing reports that the game-owned cash transaction works and that Add Cash (Direct) crashed; the raw wallet writer was removed in 419eb86. Keep that transaction implementation intact. The old TLS bridge described above was superseded by the GTAVI Master-style UpdateAll dispatcher.

### Fitness: capacities versus progression

Independent evidence from [Save Garage growth analysis @ 263dd42](https://github.com/NotHGM/save-garage/blob/263dd42fd2ea3ebf11adc4a5fe873654e0b512e8/engine/growth.py) corroborates the exact four capacity names already used by Menyoo. These are PS5 save observations, not Xbox RAM offsets. The source reports a PS5 save/reload retaining capacities at 100. Its [separate level analysis](https://github.com/NotHGM/save-garage/blob/263dd42fd2ea3ebf11adc4a5fe873654e0b512e8/engine/levels.py) describes independent physique progression.

| Existing attribute pair | JOAAT stat item | Meaning |
|---|---|---|
| 0 / 30 | 0x9DCAFF51 (healthmax) | Health capacity |
| 1 / 31 | 0xBCE54899 (staminamax) | Stamina capacity |
| 2 / 32 | 0x5370CE85 (meleestaminamax) | Melee stamina capacity |
| 3 / 33 | 0x3FCF821A (specialabilitymax) | Focus capacity |

Independently recomputed JOAAT names match current native_fitness.rs constants: rank = 0xE118B47E, points = 0x87F41B44, charlucia = 0xB3634B85, charjason = 0x25350E5C. Rename capacity controls accordingly in a future implementation.

Actual Fitness levels have a persistent currentlevel stat (0x29BF0DEE) qualified by muscle (0xBA36579A), cardio (0x151FA137), or focus (0xE391E9E5), and a matching ScriptCharacterPhysique save record (section 0x46F14889). Internal level ranges reported by the save project: Strength 0..4, Cardio 0..3, Focus 0..3. The physical-condition record additionally carries progression points; strength has a quarter-level accumulator. A stat-only write is not enough to persist the level. Save record keys and names must NOT be treated as live addresses. Level edits are still experimental even on PS5.

Xbox native candidates for read-only characterization (all from [rage.tools Xbox database @ 7ff7e0fe](https://github.com/ragetools/vi-natives/tree/7ff7e0fe131ff87fedc069024ea58b18fb07161b/natives/PLAYER)):

| Native candidate | Hash | Xbox RVA | Cells | Evidence |
|---|---|---|---|---|
| _GET_PLAYER_FITNESS_LEVEL_ENTRY | 0x55413AD8FBD994C2 | 0x04500C70 | 4/1 | Character/track table entries; low-confidence name |
| _GET_PLAYER_FITNESS_LEVEL_VALUE | 0x5E40D52A15D002D1 | 0x04500CD0 | 2/1 | Level-indexed lookup; low confidence |
| _GET_PLAYER_FITNESS_SETTINGS | 0xA55825FFCF7E16EF | 0x04500D40 | 1/1 | Settings record; out parameter needs ABI confirmation |
| _GET_PLAYER_FITNESS_TABLE_ENTRY_BY_ID | 0x27BFC989DE9F7B5B | 0x04500D90 | 3/1 | Record lookup; low confidence |
| _GET_PLAYER_FITNESS_TABLE_ENTRY_BY_LEVELS | 0x2F989D7004B07C3F | 0x04500DF0 | 4/1 | Level-dependent table; low confidence |

Do not treat these table getters as current-level setters. First compare read-only character stats and persistent currentlevel values before and after a normal workout. Locate the live physique script's update path and verify pointer/out-buffer layouts before calling the table getters. Avoid modifying or copying GPL save-editor code into this Rust project; the table above records independent names/hashes and summarized research only.

### Focus: live meter, capacity, and unlock

The [Save Garage player analysis](https://github.com/NotHGM/save-garage/blob/263dd42fd2ea3ebf11adc4a5fe873654e0b512e8/engine/player.py) also identifies attribute slot 24 as a candidate persistent special-meter field. Its source warns the game rewrites this field during save. It is not a verified replacement for the live ability-meter getter/setter. A future diagnostic can read slot 24 alongside both enabled live ability slots and compare them during use, then decide which actually tracks the HUD. Do not write slot 24 merely because the save editor labels it a meter.

- [_CHANGE_PED_SPECIAL_ABILITY_METER](https://github.com/ragetools/vi-natives/blob/7ff7e0fe131ff87fedc069024ea58b18fb07161b/natives/PLAYER/_ChangePedSpecialAbilityMeter.md): 0x8C63A2329E25363C, Xbox RVA 0x044FCBF0, 6/0 cells. Research cites refill call sites, slots 0/1; two boolean arguments still need semantic verification.
- [SET_SPECIAL_ABILITY_MULTIPLIER](https://github.com/ragetools/vi-natives/blob/7ff7e0fe131ff87fedc069024ea58b18fb07161b/natives/PLAYER/SetSpecialAbilityMultiplier.md): 0x7CFBFA5CE1F132D0, RVA 0x04508A50, 1/0. [_RESET_SPECIAL_ABILITY_MULTIPLIER](https://github.com/ragetools/vi-natives/blob/7ff7e0fe131ff87fedc069024ea58b18fb07161b/natives/PLAYER/_ResetSpecialAbilityMultiplier.md): 0xA124491FF5466661, RVA 0x04505DF0, 0/0. No validated interpretation of zero or restoration of previous global value; do not assume zero gives infinite Focus.
- The built-in Unlimited Focus cheat is a separate path. Community [cheat unlock mapping](https://github.com/NotHGM/save-garage/blob/263dd42fd2ea3ebf11adc4a5fe873654e0b512e8/engine/cheatdata.py) provides an unlock ID, not a live cheat flag index. Trace the story cheat handler rather than guessing offsets. Built-in cheat activation may affect saving/achievements.

### Stamina modifiers: strongest additional runtime candidate

[GTAVI Master game_features.cpp @ c274e4d](https://github.com/oakboat/gta6master/blob/c274e4d0ee0753a1a52e620675276633a5c7c5b8/src/game_features.cpp) implements depletion/recharge multipliers, capturing the original values and restoring them on disable/entity change. This has actual same-platform trainer source; isolated gameplay verification for these four handlers is still needed.

| Native | Hash | Xbox RVA | Cells |
|---|---|---|---|
| _GET_STAMINA_DEPLETION_MULTIPLIER | 0xA65F76A47DA0922A | 0x04BCE950 | 2/1 |
| _GET_STAMINA_RECHARGE_MULTIPLIER | 0x09CB540F1897814D | 0x04BCE9C0 | 2/1 |
| _SET_STAMINA_DEPLETION_MULTIPLIER | 0x7A276DB410A5C2DD | 0x04BDB850 | 3/0 |
| _SET_STAMINA_RECHARGE_MULTIPLIER | 0xC5754B5BCBA36066 | 0x04BDB8B0 | 3/0 |

Prefer a bounded 0..5x slider, readback, and restore-on-disable/character-change on the script thread; never blindly restore to 1.0. This can replace periodic stamina replenishment if zero depletion is validated.

### Vest: item acquisition and equipment are separate

The PS5 save project's player analysis corroborates two concrete garments (Lucia 0xAA9DECEF, Jason 0x63EEBFA8), wardrobe slot 0x9FD13851, and vest armour in part 1 with observed capacity 150. It reports a PS5 test on 2026-11-30 in which the bar appears when the vest is worn. Acquiring/equipping through Xbox natives remains unverified. Distinguish item ownership, equipped item GUID, outfit kit, and current armour; an armour refill is not a vest purchase. First check item validity in the Xbox database and quantity via [_INVENTORY_GET_ITEM_QUANTITY_WITH_ITEMID](https://github.com/ragetools/vi-natives/blob/7ff7e0fe131ff87fedc069024ea58b18fb07161b/natives/INVENTORY/_InventoryGetItemQuantityWithItemid.md) (0x0368842118780FA2, RVA 0x03E8A820, 3/1). Only then investigate an owned-item equip path with the already catalogued _INVENTORY_EQUIP_ITEM_WITH_GUID. Do not use the cash reward hash or assume a garment can use the same transaction.

### Bank: account hierarchy and ledger

[Save Garage money analysis](https://github.com/NotHGM/save-garage/blob/263dd42fd2ea3ebf11adc4a5fe873654e0b512e8/engine/money.py) distinguishes spendable checking, savings, pending balance, cash, and safehouse stash. The bank has nested money containers and a separate ledger; shown and spendable balances can diverge. Independently computed JOAAT: slotid_banks 0xC83AE766, slotid_currency_cash_container 0x58DD14DA, property_storage 0xBAD2E902. These names do not establish a safe live bank deposit ABI. [_INVENTORY_TRANSFER_ITEM](https://github.com/ragetools/vi-natives/blob/7ff7e0fe131ff87fedc069024ea58b18fb07161b/natives/INVENTORY/_InventoryTransferItem.md) (0x7145869C1D7EF209, RVA 0x03E8B650, 7/1) appears to transfer items between inventories; it is not evidence that a transfer updates the bank ledger.

Current UI issue to address separately: wallet.rs already reads distinct cash, stash, bank and total, but hook.rs publishes stash in cash_bank and folds bank into other_accounts. The Cash & Bank menu's "Bank / Stash" is thus ambiguous. Expose actual bank and stash as separately validated read-only fields before implementing any deposits. Preserve successful cash transactions and do not resurrect raw inventory writes.

### Implementation priorities

1. Read-only active-character capacity/level/meter diagnostics; correct capacity labels.
2. Stamina depletion/recharge modifiers with reversible state and script-thread validation.
3. Investigate actual Focus refill and built-in infinite-Focus path without guessing flags.
4. Verify vest ownership and equip existing item before acquisition.
5. Separate bank/stash readouts, then identify game-owned bank deposit/ledger path.

No executable or configuration changes were made in this research update. PS5 save evidence is corroboration of names and game data semantics, not proof of Xbox live memory layout or native effects.
