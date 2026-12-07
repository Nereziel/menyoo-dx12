# How to Customize Menyoo DX12 (Easy Beginner's Guide)

Welcome! **You do not need to know how to code or make mods to use this guide.**

Everything below is written in plain English with simple **Step 1, Step 2, Step 3** instructions. Most customizations only take Notepad and 1 or 2 minutes — and if you ever want to build your own full plugin later, Section 7 walks you through it from scratch!

> **Super Useful Shortcut:** Almost every time you edit a file in your `menyooStuff` folder, you **don't** have to restart your game. Just switch back to the game and press **`Ctrl + F7`** — Menyoo reloads your changes right away!

---

## What's Inside This Guide

1. [Quick Overview: What Can You Change?](#1-quick-overview-what-can-you-change)
2. [One-Click Scripts in Notepad (No Coding!)](#2-one-click-scripts-in-notepad-no-coding)
3. [Colors, Themes, Fonts, Speedometer & Hotkeys](#3-colors-themes-fonts-speedometer--hotkeys)
4. [Change the Menu Sound Effects (`.wav` Files)](#4-change-the-menu-sound-effects-wav-files)
5. [Translate Menyoo Into Your Own Language](#5-translate-menyoo-into-your-own-language)
6. [Share Outfits, Cars, Maps, Pictures & Item IDs](#6-share-outfits-cars-maps-pictures--item-ids)
7. [Make Your Own Plugin Addon (Beginner Walkthrough)](#7-make-your-own-plugin-addon-beginner-walkthrough)

---

## 1. Quick Overview: What Can You Change?

Everything Menyoo uses lives inside the **`menyooStuff`** folder (right next to `dxgi.dll` in your game folder).

| What You Want to Do | How Hard Is It? | What You Need | Folder Inside `menyooStuff` |
| :--- | :--- | :--- | :--- |
| **Run a bunch of cheats in 1 click** | Super Easy (1 min) | Notepad | `menyooStuff\scripts\` |
| **Change colors, speedometer & hotkeys** | Super Easy (1 min) | In-Game Menu or Notepad | `menyooStuff\menyooConfig.ini` |
| **Swap menu click / beep sounds** | Super Easy (2 min) | Any `.wav` sound file | `menyooStuff\Sounds\` |
| **Use your own custom font** | Super Easy (1 min) | Any `.ttf` or `.otf` font | `menyooStuff\Fonts\` |
| **Translate the menu to your language** | Easy (10 min) | Notepad | `menyooStuff\languages\` |
| **Share saved cars, outfits & maps** | Super Easy (1 min) | Copy & Paste files | `menyooStuff\{Maps,Outfits,Vehicles}\` |
| **Swap menu preview pictures** | Easy (2 min) | `.png` picture files | `menyooStuff\Previews\` |
| **Build your own new menu tab/addon** | Beginner Friendly (10 min) | Free Rust installer | `menyooStuff\plugins\` |

---

## 2. One-Click Scripts in Notepad (No Coding!)

Think of a `.ms` script like a **to-do list** for Menyoo. Instead of clicking 6 different toggles every time you launch your game, you write them down once in Notepad — and then Menyoo runs the whole list for you in a single click!

### How to Make Your First Script (30 Seconds)

1. Open your game folder and double-click **`menyooStuff`**, then open the **`scripts`** folder.
2. Right-click empty white space -> click **New -> Text Document**.
3. Name it **`my_setup.ms`** (if Windows leaves `.txt` on the end, don't worry — `.txt` files work too!).
4. Open the file in Notepad, copy-paste this block, and save (`Ctrl + S`):

```text
# Lines starting with # are just notes for yourself (Menyoo ignores them)
notify My Setup | Turning on God Mode & Sunset!
god_mode on
never_wanted on
set_time 18 30
set_weather 0 false
notify My Setup | All done -- have fun!
```

5. Go back into your game and press **`Ctrl + F7`** to refresh.
6. Open Menyoo -> **`Scripts & Macros`** -> click **`my setup`**. Done!

### 3 Ready-Made Starter Scripts You Can Use Right Away

We already made three fun starter scripts for you inside the **`examples/scripts/`** folder — just copy any of them into **`menyooStuff\scripts\`**:

- **[`examples/scripts/god_cruise.ms`](../examples/scripts/god_cruise.ms)** — Turns on God Mode, Never Wanted, clear sky, sunset (`18:30`), and normal game speed.
- **[`examples/scripts/chaos_party.ms`](../examples/scripts/chaos_party.ms)** — Turns on Rainbomizer traffic & street NPCs at night (`21:00`) with two quick slow-motion bursts.
- **[`examples/scripts/quick_setup.ms`](../examples/scripts/quick_setup.ms)** — Resets everything to a clean sunny midday (`12:00`) sandbox with God Mode and Never Wanted on.

### Simple List of Script Commands

You can mix and match any of these commands — just put **one command per line**:

| Command | Example | What It Does |
| :--- | :--- | :--- |
| `notify Title \| Message` | `notify Drift Mode \| Let's go!` | Pops up a message box on your screen. |
| `wait <milliseconds>` | `wait 1000` | Pauses before the next line (`1000` = 1 second, `500` = half a second). |
| `god_mode on` / `off` | `god_mode on` | Turns God Mode on or off. |
| `never_wanted on` / `off` | `never_wanted on` | Turns Never Wanted on or off (and clears current cops). |
| `set_time <hour> <min>` | `set_time 18 30` | Changes the time of day (`0` to `23` for hours, `0` to `59` for minutes). |
| `set_weather <num> <lock>` | `set_weather 0 false` | Changes weather (`0` = sunny; use `true` to lock it or `false` to unlock). |
| `set_time_scale <speed>` | `set_time_scale 0.50` | Changes game speed (`0.50` = half-speed slow-mo, `1.00` = normal, `2.00` = 2x fast). |
| `tp <x> <y> <z>` | `tp 120.5 -450.0 32.0` | Teleports you (and your car) to exact map coordinates. |
| `spawn_vehicle <ID> true` | `spawn_vehicle 0x123456789ABCDEF0 true` | Spawns a car using its copied ID (`true` puts you inside the driver's seat). |
| `spawn_ped <ID> <role>` | `spawn_ped 0x123456789ABCDEF0 defender` | Spawns a character (`neutral`, `defender` bodyguard, or `attacker`). |
| `give_item <ID> <amount>` | `give_item 0x12345678 1` | Gives an item or weapon using its copied ID. |
| `equip_item <ID>` | `equip_item 0x12345678` | Equips a piece of clothing using its copied ID. |
| `rainbomizer_traffic on` / `off` | `rainbomizer_traffic on` | Turns random traffic cars on or off. |
| `rainbomizer_peds on` / `off` | `rainbomizer_peds on` | Turns random street characters on or off. |
| `repeat <count>` ... `end` | `repeat 3` ... `end` | Runs everything between `repeat` and `end` that many times. |

> **Where do I get those `0x...` IDs?** You never have to guess them! Highlight any car, character, or outfit inside Menyoo, click **Copy Hash**, and then press **`Ctrl + V`** straight into Notepad.

---

## 3. Colors, Themes, Fonts, Speedometer & Hotkeys

Think of **`menyooStuff\menyooConfig.ini`** like Menyoo's personal settings notebook. Every time you change something in **`Main Menu -> Settings`**, Menyoo writes it here automatically.

### Set One-Key Shortcuts for Your Favorite Cheats (Right Inside the Game!)

You don't even have to open Notepad to bind hotkeys:

1. Open Menyoo -> **`Settings -> Custom Keybinds`**.
2. Click any cheat you use a lot (`Ragdoll`, `No-Clip`, `God Mode`, `TP Waypoint`, `Repair Vehicle`, `Clean Player`, `Clear Wanted`, `Super Jump`, `Telekinesis`, or `Spawn Last Vehicle`).
3. Press **any single key on your keyboard** (like `K`, `J`, `F9`, or `NUMPAD5`) to assign it — or press **`Esc`** to clear it.
4. Close the menu and tap that key anytime!

### Editing `menyooConfig.ini` in Notepad (Optional)

If you ever want to peek inside or tweak settings by hand, open **`menyooStuff\menyooConfig.ini`** in Notepad. Lines starting with `;` are just helpful notes. Here are the most popular settings:

```ini
[settings]
open_key = F7                          ; Key to open/close Menyoo (F7, F8, F9, F10, or INSERT)
modern_ui = true                       ; true = Modern style, false = Classic style
mouse_support = true                   ; Lets you click and scroll options with your mouse
block_all_game_input_while_open = true ; Stops accidental punches/camera spins while menu is open
language = en                          ; Menu language (en, es-ES, fr-FR, pt-BR, tr-TR, etc.)

[hud]
display_fps = false                    ; Show an FPS counter on screen
display_speedo = true                  ; Show a speedometer while driving
speedo_metric = false                  ; false = MPH, true = KM/H
display_clock = false                  ; Show the clock on screen
display_xyzh = false                   ; Turn on briefly to see your X/Y/Z coords for scripts

[gameplay]
god_keep_dirt_blood = false            ; true = God Mode keeps dirt, blood & battle scars visible
telekinesis_unarmed_lt = false         ; Keeps unarmed LT greetings from knocking NPCs over
npc_health_mult = 1.00                 ; Make nearby NPCs tougher (1.00 = normal, up to 10.00 = boss fights!)

[keybinds]
ragdoll = K
noclip = F3
godmode = NONE
tp_waypoint = NONE
repair_veh = NONE
clean_player = NONE
clear_wanted = NONE
super_jump = NONE
telekinesis = NONE
spawn_last_veh = NONE

[plugins]
enabled = true                         ; Lets Menyoo load any .dll addons placed in menyooStuff\plugins\
```

Save the file and press **`Ctrl + F7`** in-game to load your changes!

### Custom Themes & Custom Fonts

- **Save & Share Themes:** Pick your favorite colors under **`Settings -> Themes`** or **`Settings -> Menu Colours`**, then click **`Save Current Theme As... (.ini)`**. Send that `.ini` file to friends so they can use your exact theme!
- **Custom Fonts:** Drop any `.ttf` or `.otf` font file into **`menyooStuff\Fonts\`** and restart your game — Menyoo loads it automatically!

---

## 4. Change the Menu Sound Effects (`.wav` Files)

Want retro clicks, sci-fi beeps, or your own favorite sound effects when scrolling the menu?

1. Open **`menyooStuff\Sounds\`**.
2. Drop in any short `.wav` sound files and rename them to match the sound you want to replace:

| Exact File Name | When You Hear It |
| :--- | :--- |
| `focus_in.wav` | Opening Menyoo |
| `nav_up_down.wav` | Moving up and down the menu |
| `nav_left_right.wav` | Changing a slider or option left/right |
| `select.wav` | Clicking / toggling an option |
| `back.wav` | Going back or closing the menu |
| `text_arrive.wav` | When a notification pops up |
| `error.wav` | When an action is locked or not available |

3. Go back in-game and press **`Ctrl + F7`** (or open **`Settings -> Sound Settings -> Reload Custom WAVs`**). Click **`Test Frontend Cues`** to try them out right away!

> **Sound Tip:** Standard `.wav` files work best when they are short (under half a second). You don't have to replace all 7 — any file you skip will just keep Menyoo's default sound.

---

## 5. Translate Menyoo Into Your Own Language

Menyoo already comes with **English**, **Spanish (`es-ES`)**, **French (`fr-FR`)**, **Portuguese (`pt-BR`)**, and **Turkish (`tr-TR`)**. You can add your own language in Notepad — no coding needed!

### Step-by-Step

1. Open **`menyooStuff\languages\`**.
2. Make a copy of **`es-ES.json`** (or **`tr-TR.json`**) and rename your copy to your language code — for example **`de-DE.json`** (German), **`it-IT.json`** (Italian), **`pl-PL.json`** (Polish), or **`ru-RU.json`** (Russian).
3. Open your new file in Notepad. Look at the top few lines:

```json
{
  "code": "de-DE",
  "name": "Deutsch",
  "strings": {
    "Main Menu": "Hauptmenü",
    "Player Options": "Spieler-Optionen",
    "Vehicle Options": "Fahrzeug-Optionen",
    "Weapon Options": "Waffen-Optionen",
    "Settings": "Einstellungen"
  }
}
```

4. **Just follow 3 simple rules:**
   - **Never edit the words on the LEFT side** (before the `:`) — Menyoo uses those exact English words to match each button.
   - **Only change the words inside the `"quotes"` on the RIGHT side** to your language. Try to keep menu button names short (around 40 letters or less) so they fit neatly in the menu!
   - **Don't delete the commas `,`** at the end of lines (and leave NO comma on the very last line before `}`).
   - If you don't finish translating every line, that's totally fine — any line you skip simply shows up in English.
5. Save the file in Notepad (**File -> Save As -> make sure Encoding is set to `UTF-8`**).
6. In-game, go to **`Settings -> Menu Language -> Reload Language Packs`**, then switch **`Language`** to your new language!
7. **Want everyone to enjoy your translation?** Share your `.json` file on our GitHub page ([`https://github.com/joeplenty/menyoo-dx12`](https://github.com/joeplenty/menyoo-dx12)) or Discord so we can include it in the next release!

---

## 6. Share Outfits, Cars, Maps, Pictures & Item IDs

When you save something inside Menyoo, it drops a single clean file right into your **`menyooStuff`** folder — making it super easy to share with friends or install community creations!

| Folder | What Goes Inside | How to Use |
| :--- | :--- | :--- |
| `menyooStuff\Outfits\` | Saved outfits & body presets (`.json`) | Save via **`Wardrobe -> Save Current Outfit + Body...`** — drop a friend's `.json` here to wear it! |
| `menyooStuff\Vehicles\` | Saved custom cars (`.json`) | Save via **`Vehicle Options -> Saved Vehicles -> Save Current Vehicle Build...`** — drop `.json` files here to spawn them! |
| `menyooStuff\Maps\` | Custom object / stunt maps (`.json`) | Save via **`Object Spooner -> Save Current Stunt Map...`** — drop `.json` maps here to load them! |
| `menyooStuff\Previews\` | Custom preview pictures (`.png`) | Drop `.png` images here (widescreen `512x256` looks great) to customize menu pictures! |

### Copying & Using Item IDs (Hashes)

Every character, vehicle, prop, and clothing piece has a unique ID code starting with `0x` (think of it like a barcode):

- **Copy Any ID in 1 Click:** Highlight any item in the **Ped Spawner**, **Vehicle Spawner**, **Prop Spawner**, or **Wardrobe** — you'll see its `0x...` ID in the bottom bar. Click **Copy Hash** to copy it straight to your clipboard!
- **Apply a Clothing ID Directly:** Go to **`Wardrobe & Outfits -> Apply Component Hash / ID`**, press **`Ctrl + V`** to paste any clothing ID you copied (or got from a friend), and press **`Enter`** to put it on immediately!

---

## 7. Make Your Own Plugin Addon (Beginner Walkthrough)

Want to go even further and add **your own custom submenu, buttons, toggles, sliders, or on-screen HUD text** to Menyoo?

You can make a real addon `.dll` file using our free starter template — even if it's your very first time building a program! Just follow the 5 steps below one by one.

### Step 1 — Install the Free Rust Tool (Takes ~2 Minutes, One-Time Setup)

1. Go to **[https://rustup.rs/](https://rustup.rs/)** and download **`rustup-init.exe`**.
2. Double-click it and press **`Enter`** to choose the default option.
   - *If it asks you to install **Visual Studio C++ Build Tools**, click Yes / install the free **"Desktop development with C++"** option — Windows needs that to turn your code into a `.dll` file.*
3. When it finishes, open **PowerShell** (press Windows Key, type `PowerShell`, hit Enter) and type:

```powershell
cargo --version
```

If you see a version number pop up, you're all set!

### Step 2 — Download the Starter Template

In PowerShell, type these two lines (one at a time) to download the public Menyoo addon starter kit:

```powershell
git clone https://github.com/joeplenty/menyoo-dx12.git
cd menyoo-dx12
```

*(Don't have `git`? No problem! Go to [`https://github.com/joeplenty/menyoo-dx12`](https://github.com/joeplenty/menyoo-dx12), click the green **Code** button -> **Download ZIP**, unzip it anywhere, right-click inside that folder, and click **Open in Terminal / PowerShell**.)*

### Step 3 — Test-Build the Example Addon First

Before changing anything, let's prove your PC can build the ready-made example plugin. Run this one command in PowerShell:

```powershell
cargo build --release -p hello-plugin
```

Wait a few seconds — when it says **`Finished`**, look inside **`target\release\`** and you will see **`hello_plugin.dll`**! That's a real working Menyoo addon!

### Step 4 — Edit the Starter Addon to Make It Yours!

Open **`examples\hello-plugin\src\lib.rs`** in Notepad (or free VS Code).

Don't worry if it looks unfamiliar at first — **just copy-paste this clean starter block and change the words inside the `"quotes"`!** Everything is labeled in plain English:

```rust
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use menyoo_plugin_sdk::{PluginContext, define_menyoo_plugin};

// Remember whether our custom on-screen box is ON or OFF, and what speed we picked
static SHOW_HUD: AtomicBool = AtomicBool::new(false);
static MY_SPEED: AtomicU32 = AtomicU32::new(1.0f32.to_bits());

// This runs once when Menyoo loads your addon
fn on_init(ctx: PluginContext) -> Result<(), String> {
    ctx.log_info("My First Addon is starting!");

    // 1. Create your own menu inside `Main Menu -> Plugins`
    let menu = ctx
        .register_submenu("My First Addon", "My own custom Menyoo menu!")
        .ok_or_else(|| "Could not create menu".to_owned())?;

    // 2. Add a clickable button that pops up a notification with your location
    menu.on_action(
        "Show My Location",
        "Pops up a toast showing where you are standing!",
        move || {
            let text = match ctx.player_pos() {
                Some([x, y, z]) => format!("You are at ({x:.1}, {y:.1}, {z:.1})"),
                None => "Load into gameplay first to see your location!".to_owned(),
            };
            ctx.notify("My First Addon", "Hello!", &text);
        },
    );

    // 3. Add an ON / OFF toggle that draws a custom box on the top-left of your screen
    menu.on_toggle(
        "Show My Custom HUD Box",
        "Draws your own live badge in the top-left corner!",
        false,
        move |is_on| {
            SHOW_HUD.store(is_on, Ordering::Relaxed);
            ctx.notify(
                "My First Addon",
                if is_on { "HUD Turned ON" } else { "HUD Turned OFF" },
                "You can customize the text and colors right in the code!",
            );
        },
    );

    // 4. Add a Left / Right slider (from 0.25x slow-mo up to 2.00x fast)
    menu.on_slider(
        "My Speed Slider",
        "Press Left or Right to change game speed!",
        1.0,  // Starting value
        0.25, // Minimum
        2.0,  // Maximum
        0.25, // Step size
        move |value| {
            MY_SPEED.store(value.to_bits(), Ordering::Relaxed);
            let _ = ctx.set_time_scale(value);
        },
    );

    // 5. Add a sub-folder menu inside your addon (`My First Addon -> Quick Time`)
    if let Some(sub) = menu.register_child_submenu("Quick Time", "One-click time buttons") {
        sub.on_action("Golden Hour (18:30)", "Sets sunny sunset time", move || {
            let _ = ctx.set_time(18, 30, 0);
            let _ = ctx.set_weather(0, false);
            ctx.notify("My First Addon", "Sunset!", "Changed time to 18:30!");
        });
    }

    Ok(())
}

// This runs every frame while the game is running (used to draw your custom HUD box)
fn on_tick(ctx: PluginContext) {
    if SHOW_HUD.load(Ordering::Relaxed) {
        let speed = f32::from_bits(MY_SPEED.load(Ordering::Relaxed));
        // Colors are Red-Green-Blue-Transparency (0xRRGGBBAA):
        ctx.draw_overlay_rect(28, 28, 280, 38, 0x0E121EE0); // Dark see-through box
        ctx.draw_overlay_rect(28, 28, 4, 38, 0x00E5FFFF);   // Bright cyan left stripe
        let label = format!("MY ADDON  |  SPEED: {speed:.2}x");
        ctx.draw_overlay_text(42, 39, &label, 0xFFFFFFFF);  // Solid white text
    }
}

// This runs when you unload your addon or close the game
fn on_shutdown(ctx: PluginContext) {
    SHOW_HUD.store(false, Ordering::Relaxed);
    ctx.log_info("My First Addon unloaded cleanly.");
}

// Fill in your addon's name & author here!
define_menyoo_plugin! {
    name: "My First Addon",
    version: "1.0.0",
    author: "YourName",
    description: "My first custom Menyoo DX12 addon.",
    init: on_init,
    tick: Some(on_tick),
    shutdown: Some(on_shutdown),
}
```

### Step 5 — Put Your Addon Into the Game & Test It Live!

1. Save `lib.rs` and run the build command again in PowerShell:
   ```powershell
   cargo build --release -p hello-plugin
   ```
2. Copy **`target\release\hello_plugin.dll`** into your game folder's **`menyooStuff\plugins\`** folder (you can rename it to anything you want, like **`my_first_addon.dll`**).
3. Switch back to your game, open Menyoo, and go to **`Main Menu -> Plugins -> Reload Plugins`**.
4. Your brand-new **`My First Addon`** menu appears instantly — no game restart needed!

> **Already know C or C++?** There is also a tiny 25-line C example inside **`menyooStuff\plugins\README.txt`** that you can compile with Visual Studio (`cl`) or MinGW (`gcc`).

### Quick Troubleshooting (If Something Doesn't Work)

- **My addon isn't showing up under `Main Menu -> Plugins`:**
  - Open **`menyooStuff\plugins.log`** in Notepad — Menyoo writes a clear message explaining what loaded or if something went wrong.
  - Double-check that **`[plugins]`** has **`enabled = true`** in `menyooStuff\menyooConfig.ini` (it is on by default).
  - If you downloaded a `.dll` from the internet, right-click the file -> **Properties** -> check **Unblock** -> OK.
- **Windows says "File in use" when I try to copy my updated `.dll`:**
  - Go to **`Main Menu -> Plugins -> Unload All Plugins`** inside the game first! That lets you overwrite the `.dll`, then click **`Reload Plugins`** to test your new version right away.
- **Safety Reminder:** Only drop `.dll` plugins into `menyooStuff\plugins\` if you built them yourself or downloaded them from someone you trust.
