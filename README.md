# Battlemage Unified

[![License: GPL-3.0-or-later](https://img.shields.io/badge/license-GPL--3.0--or--later-blue.svg)](LICENSE)

**Battlemage Unified** is a Windows compatibility layer (`larp.exe`) and standalone desktop launcher (`larp-launcher.exe`) for running your own legal Xbox Series title files on PC, with focused Intel Arc Battlemage optimization alongside multi-GPU support (Intel Arc, AMD Radeon, NVIDIA GeForce). **No game files, copyrighted assets, or proprietary upscaler DLLs are included**—you must supply your own copy of the game and any optional vendor SDK DLLs.

---

## 1. Quick Start

1. **Download & extract** the latest Testing Build `.zip` into its own folder (for example, `C:\Games\BattlemageUnified\`). Keep `bin\shader-replace\` intact next to `bin\larp.exe`.
2. **Open `larp-launcher.exe`** and point it to your game executable (`game_scarlett_master.exe`).
3. *(Optional)* **Add Upscaler / Frame Gen DLLs** in the launcher under **`SDK & Cache` (`Ctrl+6`)** to import official Intel XeSS, AMD FSR, or NVIDIA DLSS files.
4. **Apply a preset & warm shaders:** Click **`Recommended (This PC)` → Apply**, then run **`Pre-compile Shaders`** once before your first play session.
5. **Click `PLAY`.** Basic in-game hotkeys:
   - **`F9`** — Cycle performance overlay modes (`Off` → `Minimal` → `Horizontal Bar` → `Normal` → `Dev`)
   - **`F10`** — Open the in-game settings menu
   - **`F7`** — Take a screenshot

---

## 2. Features & Recommended Settings

- **Standalone Desktop Launcher (`larp-launcher.exe`):** Manage game paths, graphics presets, optional upscaler SDKs, offline shader warming, and diagnostic bundles from one clean UI—no batch scripts or hand-editing `.ini` files required.
- **Rebuilt `F9` 4-Mode Performance HUD:** Crisp, legible live telemetry in four layouts—**`Minimal`**, **`Horizontal Bar`**, **`Normal`**, and **`Dev`**—plus `Off`.
- **Redesigned `F10` In-Game Menu:** Clean vertical-sidebar layout for live graphics, display, upscaler, overlay, audio, and control settings.
- **Shared AAA Presets:** Identical one-click presets across both the launcher and `F10`—**`Recommended`**, **`Low`**, **`Medium`**, **`High`**, and **`Ultra`**.
- **Offline `Pre-compile Shaders` (`larp warm`):** Compiles shader pipelines ahead of time so you spend less time waiting at startup and see fewer in-game compilation hitches.
- **GPU & VRAM Guidance:**
  - **Intel Arc B580 (12 GB):** Start with **`Recommended (This PC)`** (Series S profile, native streaming pool—do not manually cap `stream_budget` low) and optional **Intel XeSS** (`libxess.dll`).
  - **6–8 GB VRAM GPUs:** Use **`Recommended (This PC)`** or **`Low` / `Medium`** with the **Series S** profile, **1080p** output, and Balanced/Performance upscaling to avoid VRAM exhaustion.
  - **NVIDIA GPUs:** Run `.\bin\larp.exe nv-profile --mb 2048` (or `--mb 1024` on 8–10 GB cards) once in an Administrator PowerShell window to configure the driver shader heap.
  - **Missing VC++ runtime?** If the app fails to start with a `VCRUNTIME140.dll` / `MSVCP140.dll` error, install the [Visual C++ 2015–2022 x64 Redistributable](https://aka.ms/vs/17/release/vc_redist.x64.exe).

---

## 3. Help Us Test & Report Issues

Testing feedback across different GPUs, drivers, and presets helps stabilize every release! Inside `larp-launcher.exe`, open **System Doctor**:

- **`Copy Tester Report (Markdown)`** — Copies a ready-to-paste summary of your hardware, driver, preset, and health checks.
- **`Export Tester Bundle (.zip)`** — Packages your logs and diagnostics into a **privacy-sanitized** `.zip` archive (personal Windows profile paths are masked).

When sharing feedback or reporting a bug, please include your **GPU model**, **driver version**, **chosen preset**, **typical FPS / frame pacing notes**, and either the copied Markdown report or the exported Tester Bundle `.zip`.

---

## 4. Technical Details & References

<details>
<summary><strong>Optional Upscaler &amp; Frame-Gen DLL Paths (<code>bin\xess\</code>, <code>bin\fsr\</code>, <code>bin\dlss\</code>)</strong></summary>

<br>

Proprietary upscaler and frame-generation DLLs are not redistributed with Battlemage Unified. Use **`SDK & Cache` (`Ctrl+6`)** in `larp-launcher.exe` to import official files safely—the launcher verifies and copies **only** the exact whitelisted filenames below (ignoring unrelated files such as `libxess_dx11.dll`). You can also place them in the matching folder under `bin\` manually:

| Vendor | Folder | Whitelisted DLLs | Official GitHub Releases |
|---|---|---|---|
| **Intel XeSS** | `bin\xess\` | `libxess.dll`, `libxess_fg.dll`, `libxell.dll` | [intel/xess](https://github.com/intel/xess/releases) |
| **AMD FidelityFX (FSR)** | `bin\fsr\` | `amd_fidelityfx_dx12.dll`, `amd_fidelityfx_loader_dx12.dll`, `amd_fidelityfx_upscaler_dx12.dll`, `amd_fidelityfx_framegeneration_dx12.dll` | [GPUOpen-LibrariesAndSDKs/FidelityFX-SDK](https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/releases) |
| **NVIDIA DLSS** | `bin\dlss\` | `nvngx_dlss.dll`, `nvngx_dlssg.dll`, `sl.interposer.dll` | [NVIDIA/DLSS](https://github.com/NVIDIA/DLSS/releases) |

</details>

<details>
<summary><strong>Required Folder Layout</strong></summary>

<br>

Keep the extracted release directory intact—especially `bin\shader-replace\` and `bin\D3D12\`, which are required at runtime:

```text
BattlemageUnified\
├── larp-launcher.exe          # Standalone desktop launcher
├── LICENSE                    # GPL-3.0-or-later license text
├── OFL.txt                    # SIL Open Font License 1.1 for embedded UI fonts
└── bin\
    ├── larp.exe               # Compatibility layer runtime
    ├── shader-replace\        # Required replacement shader pack (343 files)
    ├── D3D12\                 # Required DirectX 12 Agility SDK runtime (D3D12Core.dll + d3d12SDKLayers.dll — prevents Win10 0x887E0003 and enables D3D12 Debug Layer)
    ├── xess\                  # Optional Intel XeSS DLLs (user-supplied)
    ├── fsr\                   # Optional AMD FSR DLLs (user-supplied)
    └── dlss\                  # Optional NVIDIA DLSS DLLs (user-supplied)
```

</details>

<details>
<summary><strong>Documentation Guides</strong></summary>

<br>

| Guide | What It Covers |
|---|---|
| **[Recommended Settings](docs/recommended-settings.md)** | Hardware tier detection, VRAM guidance, and automatic recommendations |
| **[Setup, Quick Start & Save Migration](docs/setup-and-quickstart.md)** | Folder setup, `nv-profile`, laptop iGPU fix, save transfers, Streamline / MFG |
| **[Releases Guide](docs/releases.md)** | Release channels, updating without losing saves or shader caches, SHA-256 verification |
| **[Troubleshooting, Exit Codes & Crash Offsets](docs/troubleshooting-and-crashes.md)** | Common exit codes (`-2005270523`, `-1073741819`, `-1073740791`, `-2147483645`) and fixes |
| **[Controls, Mouse & Keyboard, DualSense & Mods](docs/controls-and-input.md)** | Raw Input mouse look, [`controls.example.ini`](docs/controls.example.ini), DualSense HID, SDL3 pads, `mods\` loader |
| **[Frame Generation](docs/frame-generation.md)** | Frame-generation backends by GPU family and OptiScaler / MFG notes |
| **[Community FAQ](docs/faq.md)** | Common questions on UMA memory, resolution defaults, 8 GB cards, and source builds |
| **[CLI & Environment Variables Reference](docs/environment-variables.md)** | Full `larp.exe` CLI subcommands (`run`, `warm`, `zip-logs`, `nv-profile`) and `LARP_*` switches |
| **[Architecture Notes](docs/architecture.md)** | High-level runtime architecture overview |
| **[Weather Reference](docs/weather.md)** | Weather / time-of-day behavior notes |
| **[DirectStorage Benchmark](docs/dstorage-submit-benchmark.md)** | DirectStorage submission benchmark notes |
| **[Backlog Maintenance](docs/backlog-maintenance.md)** | Upstream issue/PR backlog workflow conventions |

</details>

<details>
<summary><strong>Building from Source</strong></summary>

<br>

**Prerequisites:** Windows 10/11 x64, Visual Studio 2022 C++ Build Tools (MSVC x64) + Windows 10/11 SDK (`dxc.exe`), Rust (`stable`), and Node.js (LTS, for the Tauri launcher).

**1. Build `larp.exe` and the replacement shaders:**

```powershell
$env:RUSTUP_TOOLCHAIN = 'stable'
cargo build --release -p larp
```

Outputs `target\release\larp.exe` and `target\shader-replace\` (copy both to `bin\larp.exe` and `bin\shader-replace\` when assembling a portable folder).

**2. Build `larp-launcher.exe` (Tauri v2 + React/Vite):**

```powershell
Set-Location apps\larp-launcher
npm ci
npm run tauri build
```

Outputs `apps\larp-launcher\src-tauri\target\release\larp-launcher.exe`.

**3. Verify with workspace tests:**

```powershell
cargo test --workspace
```

*(Note: `larp.exe` dynamically links the Visual C++ runtime and requires the [Visual C++ 2015–2022 x64 Redistributable](https://aka.ms/vs/17/release/vc_redist.x64.exe) on target machines.)*

</details>

<details>
<summary><strong>Credits &amp; Licenses</strong></summary>

<br>

### Project License
Licensed under the **GNU General Public License v3.0 or later (`GPL-3.0-or-later`)**. See [LICENSE](LICENSE).

### Embedded Fonts License
In-game HUD/menu typography (**Open Sans** and **JetBrains Mono**) and launcher UI fonts are licensed under the **SIL Open Font License 1.1 (`OFL-1.1`)**. See `OFL.txt` in release packages or [`crates/larp-gpu/assets/fonts/OFL.txt`](crates/larp-gpu/assets/fonts/OFL.txt).

### Upstream Foundations
Battlemage Unified builds on the work of the upstream `larp` ecosystem:
- **[LarpCity (`larpcity/larp`)](https://github.com/larpcity/larp)** (`GPL-3.0-or-later`) — upstream enhanced compatibility layer, shader/GPU improvements, and community fixes.
- **CNF (`larp` commit `1c2a608`, `GPL-3.0-or-later`)** — original `larp` base preserved untouched on the upstream [`stock-original`](https://github.com/larpcity/larp/tree/stock-original) branch.
- **[VIctory](https://github.com/Marvisak/VIctory)** by Marvisak and contributors (`GPL-3.0-or-later`).
- **[Darner](https://github.com/tyr0nsur/Darner)** and contributors (`GPL-3.0-or-later`) for DualSense HID, button prompts, `nv-profile`, HDR10, exposure, AMD `amdxc64` fixes, phone audio, direct mouse camera, and Z-ROX controller hold.
- **[XCL](https://github.com/ivall/xcl)** by ivall and contributors (`GPL-2.0-only`) as behavioral reference.

### Upstream Community Contributors & Maintainers
Thanks to everyone whose PRs, debugging, DRED/RGD captures, and hardware testing made the upstream LarpCity foundation possible:
- **Core Reviewers, GPU, Shaders, Memory & Stability:** `@vanya890`, `@ZerefDragnee1l`, `@Kal0s-design`, `@weidana678-star`, `@snakeed`, `@erdtreefaithful`, `@yyc160`, `@kadiratesdev`, `@ambrosia-works`, `@Lakanya`, `@smacket-dev`, `@prikhi`, `@SteamEngineAmur`, `@ExzoTikStyle`, `@unluckiestly`, `@mikakod`, `@az1111mb`, `@HolyRoses`, `@DriifterSelf`, `@Logan1h`, `@iws322112`, `@rtho782`, `@kirksw`, `@talfour`, `@Sans0001010`, `@owsware`, `@Bud-Open`, **Mitto** (`drawn-pipelines.txt` hot-PSO residency design).
- **AMD RDNA Debugging, Live-Quads Breakthrough & Community Forks:** `@Dyll-Dot`, `@Skilletz-ttv`, `@Spo7ty`, `@iceboerg00` (`larp-amd`), `@Bov3rs` (`larp-amd`), `@Zelbrad` (`VIda-LARP`), `@StormicK` (`larp-amd-linux`), `@MrStuffnStuff` ([`MrStuffnStuff/larp-amd-linux`](https://github.com/MrStuffnStuff/larp-amd-linux)).
- **Linux / SteamOS / Proton:** `@cadae`, `@r32601366`.
- **Controls, Input, Ultrawide, UI & Localisation:** `@greedtv92`, `@IndianStalker`, `@Kassadd`, `@860776819`, `@Logard0`, `@Lynat1k`, `@Wraithstalker90`, `@H-Bole`, `@Magn-coder`, `@SheppardX`, `@Omnicrash`, `@compl3xity1337`.
- **Fluxer Community Moderators:** **Xinsys** (`Xinsys#6772`) and **NotPecunia** (`9soqko#7988`).

</details>
