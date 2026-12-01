# Changelog

All notable updates to **Menyoo DX12** (`dxgi.dll` universal DirectX 12 overlay + cleanroom trainer).

## v2.0.0 — Latest Update

### New Features
- **Player Skin / Model Changer (`Player Options → Skin / Model Changer`):** Become ANY playable ped skin/model from the live game catalog (Story/Player skins, NPCs/Civilians, Animals/Wildlife, or custom `0xHASH64`/name) with full post-swap camera rebinding, **Restore Original Character**, and automatic **Wardrobe** outfit refresh so you can customize clothing on whichever skin you're wearing.
- **Body Fat, Muscle & Height (`Player Options → Body, Fat & Muscle`):** Live **Body Fat** (`-1.50` Ultra Skinny to `+2.00` Super Fat), **Body Muscle / Brawniness** (`-0.50` Lean to `+2.00` Hulk), and **Body Height / Scale** (`0.50x` Mini to `2.00x` Giant) sliders dynamically discovered from `body_morph_table`, plus **Lock Fat/Muscle Across Outfits**, 6 quick physique presets, and all 16 native engine body build presets.
- **Outfits by Numeric ID / Hash (`Player Options → Wardrobe & Saved Outfits`):** Live **Active Outfit ID** display (`#idx / N (0xHASH)`), exact **Outfit Numeric ID Stepper** (`#0..#N-1`), **`Apply Outfit by Numeric ID / Hash...`** prompt (accepts numeric index `15`/`#60`, hex hash `0x...`, decimal hash, or JOAAT32 name), and `#ID [0xHASH]` shown on every outfit row.
- **Disable / Adjust NPCs & Traffic (`Misc Options` & `Peds, Squad & AI`):** 1-click **Disable All NPCs (Ghost Town)** and **Disable All Traffic (Empty Roads)** toggles that zero all population globals AND clear nearby NPCs/vehicles continuously (cleanly restoring `1.00x` when turned off), plus widened **Ped Density** (`0.00x – 3.00x` across all 6 globals) and **Traffic Density** (`0.00x – 3.00x`) sliders.
- **World LOD (Level of Detail) Scale (`Misc Options` & `Vision Hax`):** Live native `OverrideLodscaleThisFrame` **World LOD Scale** slider (`0.10x` Ultra-Low/FPS boost to `3.00x` Ultra-Sharp distant detail) with 5 instant presets (`0.25x`, `0.50x`, `1.00x`, `1.75x`, `2.50x`).
- **First-Person Mode (`Player Options → First-Person & Camera`):** Live on-foot eye-level POV (auto-hides own body to prevent head/hair clipping, cleanly restores on exit) + Vehicle **Driver Seat / Hood Cam / Bumper Cam** presets + live **FP FOV**, **Eye Height**, and **Forward Offset** sliders + automatic cutscene guard.
- **Detached Photo / Drone FreeCam & Mannequin Freeze:** Fly ONLY the camera freely using your custom FreeCam binds while your character stays posed, **Teleport Player To Photo Cam**, and **Freeze World (Mannequin Photo Mode)** to pause nearby NPCs, traffic & world clock mid-action.
- **Customizable FreeCam Keybinds (`Settings → FreeCam Keybinds`):** Live `<Press Key...>` capture (`Enter`, `Esc` cancels, `Backspace` unbinds) with key-swallowing, Left/Right cycling, 5 instant presets (**WASD**, **ZQSD AZERTY**, **WASD + E/Q**, **Arrows + PgUp/PgDn**, **Numpad Flight**), optional 1-key **Quick Toggle Hotkey**, and `[freecam]` persistence in `menyooConfig.ini`. Vehicle Fly also uses your custom Up/Down/Turbo binds.
- **NPC Vehicle Chaos & Superpowers:**
  - **Mayhem / Aggressive Traffic**, **Launch Looked-At Car**, **Explode Looked-At Car**, and **Steal Nearest Car Instantly**.
  - **Orbital Strike At Crosshair** (5-stage cascading sky-to-ground beam), **Hulk Ground Slam** (instant + `Space+E` / `LB+X` hotkey), and **Grapple / Web Pull** (Hold `G` / `LB+RB`).

### Universal DirectX 12 Proxy & Compatibility
- **Works across all DirectX 12 games:** Full SDR (`RGBA`/`BGRA`), sRGB, Typeless, **HDR10** (`R10G10B10A2`), and **scRGB FP16 HDR** support, Win32 + UWP/Game Pass (`CoreWindow`) + Composition swapchains, `Present`/`Present1`, `ResizeBuffers`/`ResizeBuffers1`, `DXGI_PRESENT_TEST`, and multi-device safety (zero COM refcount held on the game's swapchain).
- **ReShade / OptiScaler / Special K Chaining:** Automatically chains `dxgi_chain.dll` or `dxgi.dll.bak` while falling back to `System32\dxgi.dll` for any unexported internal functions.
- **Universal DX12 Mode (zero dead buttons):** On any DX12 title without a matching `rvas.json`, shows only 100%-working universal tools (**Vision Hax** 16 HLSL shaders, live **FPS / VRAM / RAM** Telemetry Bar, **Frame Rate Cap**, **PNG Screenshot** for SDR/HDR10/FP16, **Live Memory Scanner**, and **Themes**).
- **Instant PE Base Detection & Diagnostics:** Uses `K32EnumProcessModules` (0.05 ms, immune to heap fragmentation), multi-path `rvas.json` auto-discovery, live menu unlock on hook attach, `Ctrl+F7` re-scan, and writes `menyooStuff\menyoo_proxy.log` on launch.

### Fixes & Packaging
- **Drag-and-Drop + 1-Click Installer:** Release zip now ships both `Install-Menyoo.cmd` and a ready-to-drop `dxgi.dll` + `menyooStuff/` folder (Schema v13 with 285+ active RVAs, 32 studio preview PNGs, default `0.00 ms` closed-menu config), auto-unblocks downloaded files (`Unblock-File`), replaces empty `"0x0"` template `rvas.json` files, and warns if installed into a game data folder instead of the runner `.exe` folder.
- **Config Hotkeys:** Accepts both `open_key` and `startup_key` in `menyooConfig.ini` using VK numbers (`118`, `121`) or key names (`F7`, `F10`, `INSERT`).
- **Controller & Armory Fixes:** Fixed `RB + D-Pad Left` repeated open/close/re-open toggle, removed the inventory-cluttering `Give All Weapons` flood button in favor of `Give Balanced Wheel Loadout` + Weapon Browser, and verified visible MetaPed bodyguards/clones, live 3D FOV, vehicle doors/paint, and Spooner props.
