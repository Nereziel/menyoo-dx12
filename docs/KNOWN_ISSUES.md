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
