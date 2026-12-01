# Known Issues & Fixes

- **Menu doesn't open in-game:**
  - Make sure `dxgi.dll` is in the **exact same folder as the Windows `.exe`** that renders DirectX 12 (if using an emulator/runner, install into the **runner `.exe` folder**, NOT the game files folder!).
  - Check `menyooStuff\menyoo_proxy.log` right after launching — if that file wasn't created, `dxgi.dll` is in the wrong folder.
  - To change the hotkey in `menyooStuff\menyooConfig.ini`, set `open_key = F10` (or `open_key = 121`).
  - Set `MENYOO_DX12=0` to disable temporarily without deleting `dxgi.dll`.
- **Anti-cheat / online games:** Do **not** drop `dxgi.dll` into multiplayer/anti-cheat games — offline single-player only.
- **Trainer cheats say "Hook Off":** `rvas.example.json` is all `"0x0"` by design. Put your local `rvas.json` inside `<game-folder>\menyooStuff\` and press **`Ctrl + F7`** to reload live.
- **Weapons won't equip in safe zones:** Engine restriction inside certain hubs/neighborhoods. Step outside the zone or use Fun Guns.
- **Invisible bodyguards / clones:** Set `meta_ped_outfit_store`, `get_ped_metaped_comp`, `lookup_metaped_outfit`, `pick_random_metaped_outfit`, `apply_metaped_outfit_direct`, and `reset_entity_alpha` in your local `rvas.json`.
- **FOV slider doesn't visually zoom:** Set `hooks.cam_update_callsite`, `hooks.cam_update_orig_target`, and `globals.cam_fov_deg` in `rvas.json`.
- **FPS drop with menu closed:** Keep persistent HUD widgets (`display_clock`, `display_xyzh`, `display_fps`, etc.) OFF in `menyooConfig.ini` for `0.00 ms` closed overhead.
- **No preview cards showing:** Re-run `Install-Menyoo.cmd` (copies `assets/Previews/` to `menyooStuff/Previews/`) and turn **Settings → Preview Cards** ON.
- **Default Windows fonts used:** Drop `.ttf`/`.otf` fonts you own into `menyooStuff/Fonts/`.
- **Vehicles spawning in water / walls:** Move to flat open ground before spawning large vehicles.

## Waypoint teleport

- Enable **RVA Bridge Inspector → Main-Thread Cheat Hook**, set a map marker and resume gameplay. The waypoint command is processed on the simulation thread; "Waypoint Pending" is not a success message. "Position verified" means the entity stayed near the requested XYZ for at least 750 ms of observed game updates; it does not prove that destination collision is fully streamed.
- The documented Xbox Series title build `6AF783D4` (PE image size `0B06D000`) stores float XYZ with ground height at `0x076CFCE0`. Menyoo uses it only after matching the PE timestamp, size, and a known code signature. The existing `waypoint_active` flag must also be correct to avoid reusing a cleared marker. Research: [build 6AF783D4](https://github.com/KillianG/gta6-mod-sdk/blob/main/docs/build-6AF783D4.md#position-and-teleport).
- On other builds, set the optional `globals.waypoint_ground_pos` in your local `rvas.json` only if you have verified that the RVA points directly to three float coordinates with terrain Z. Leave it at zero otherwise. Legacy `waypoint_pos` and GPS XYZ still work when they contain a non-placeholder height; missing height is reported instead of guessing Z from nearby entities or the player's current location. Reload with Ctrl+F7.
- Test nearby and distant markers, including a hillside and a beach, on foot and in a vehicle. Clear the marker and test again (a valid scripted GPS objective may still be used). If the result fails, check the Inspector's Active Waypoint XYZ, `waypoint_active`, `waypoint_pos`, `current_vehicle`, and the hook. Native ground/collision handlers require a separately verified script call context; their published handler RVAs are not direct C++ function addresses.

## Runtime audit fixes

- Command enqueue success means **queued**, not executed. The dispatcher preserves queued commands while the hook-state mutex is busy; hook uninstall clears remaining general commands. Full queues reject requests instead of claiming acceptance. Coordinate and Photo Cam teleports require the simulation-thread hook.
- Auto-Pilot Drive To Waypoint now requires an active map marker and a live current vehicle, and uses the marker's XYZ rather than a guessed height. Task submission is not proof of navigation success.
- Vehicle spawner rejects overlapping requests and counts success only after resolving a changed handle to a live vehicle. Missing verification RVAs or streaming timeouts report failure.
- Cash and Bank modify only a unique explicit account slot or unambiguous documented alias. If an account is absent or ambiguous, the write is refused; automatic creation of an unknown account is deliberately disabled.
- Spooner tracked entities now require matching pool membership, entity ID and vtable. These checks reduce, but cannot eliminate, stale pointer risk. A lost selection is not silently replaced by another entity. Asynchronous placed props are not allowed to apply saved metadata to an older selection; full async scene restoration still needs a per-request metadata queue.
- Freeze World records nearby entity identities and the clock's original pause bit, rather than unfreezing arbitrary entities around the new player position. Turn it off and resume the game before disabling the hook or reloading RVAs. The existing engine API has no verified original physics-frozen-state query; NPCs already frozen by the engine before capture may still be affected. Use only in offline gameplay.
- Vehicle Radio Mute keeps the maintenance loop alive independently of other toggles. Individual damage-proof choices are preserved across the master God Mode toggle.
- True collision toggling is unavailable without a verified native, so the former freeze-as-collision control is disabled. Teleport Gun is explicitly labelled approximate aim, not a real surface raycast; the ground/raycast/streaming native ABI still needs build-specific runtime verification.
- Regression tests cover queue capacity, cash account matching, and spawn handle validation. Run `cargo test -p menyoo-dx12 --lib` and `cargo build --release` on Windows. The game-facing changes require live testing.

## Story cash and independent survival refills

- Cash: the title build `6AF783D4` uses a currency definition hash (`0x96F2DE61`) and a different money-item type hash (`0x7C407083`). The signature-checked wallet backend uses the documented per-currency iteration and title balance/HUD functions from the [MIT-licensed VIctory SDK wallet implementation](https://github.com/KillianG/gta6-mod-sdk/blob/main/src/game/wallet.cpp). It refuses multiple distinct cash items, caps writes at 2 billion, checks account/total deltas, and posts the title's HUD update only after readback. On other builds the explicit slot-based path remains available, using optional `globals.cash_item_type_hash` to distinguish item from currency definition. Bank deposits still need verified account-slot mapping. A zero or duplicate slot is not a valid balance. The SDK Rust adaptation has no SEH exception guard; live tests are required.
- Survival & Cores now offers separate Health, Armor/Vest, Stamina, Focus, Survival Cores, Special Cores, and Metabolism reset operations. Infinite Stamina no longer calls the health helper; Infinite Focus no longer refills unrelated bars. Infinite Body Armor repeats the existing armor helper. These are refills, not grants of a new inventory/wearable vest. Without a verified armor component/item native, creating a vest is not implemented. Existing build-specific core/metabolism offsets remain; unavailable components are skipped. The last refill mask reports issued operations, not verified meter levels. The former Max All Player Stats entry is renamed Refill All Survival Bars and no longer writes permanent combat flags.
