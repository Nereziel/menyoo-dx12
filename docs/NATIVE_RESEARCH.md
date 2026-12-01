# Xbox Series native research

Selected 24 GTA VI script natives from [rage.tools @ 7ff7e0fe](https://github.com/ragetools/vi-natives/tree/7ff7e0fe131ff87fedc069024ea58b18fb07161b), **xboxsx-930 / Xbox Series 1.0.2.1**. 24 of these also occur in the PS5 table as combined by [NotHGM](https://github.com/NotHGM/gta6-hash-database/blob/ea9a3accf57b6d0ca52a8f68f98d449fc2be8635/data/natives/natives.tsv). Only Xbox handler RVAs are included in [the JSON catalog](../config/native_candidates.xboxsx-930.json). Cross-table agreement is not a game test.

Native hashes generally identify the same script function across platforms; RVAs, internal offsets and TLS may differ. The handler takes a native context rather than the C-like declaration below. GUID entities can use two 64-bit cells. See [runtime ABI research](https://github.com/RAGEngineer/GTAVI-Native-Database/blob/main/docs/RUNTIME_SETUP.md). Do not use these as direct fn_* RVAs. The experimental fitness bridge requires a matching build, handler hash and active script TLS.

## Integration blockers

- Keep the working waypoint teleport. Raycast and streaming require bounded asynchronous operations and cleanup.
- Spooner collision: read and restore original collision state for the same live entity; never substitute physical freeze for collision.
- Inventory: distinguish item-definition hash, short item ID, slot hash and instance GUID. Validate item and slot, acquire using a verified transaction, wait for the instance GUID, equip and verify. No unverified request struct.
- Fitness: slots 0/30, 1/31, 3/33 are candidates, not a confirmed ordering of Strength/Cardio/Focus. Temporary boosts differ from permanent progression.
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
