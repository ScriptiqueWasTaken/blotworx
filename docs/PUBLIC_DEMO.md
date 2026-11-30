# Blotworx Engine v0.5.0 — Getting Started

Blotworx Engine is a standalone native Rust runtime for the Epic Mickey campaign using files imported from your own North American Wii disc image. The download contains the engine only — no proprietary game files are included.

## Quick Start

1. Extract the ZIP archive to a folder you can write to.
2. Open **Blotworx.exe** and choose or drop your disc image (`ISO`, `GCM`, `RVZ`, `WBFS`, `WIA`, `CISO`, `GCZ`, `NFS`, or a `ZIP` containing one supported image).
3. Wait for setup to finish. From the title screen, press **Enter** or your controller's **A** button, select **Start Game**, and choose one of the 3 save slots.

Game data and saves are stored in separate folders under `%LOCALAPPDATA%\Blotworx Engine`. Keep your original disc image if you ever want to reimport it.

## Controls

- **Move**: `WASD` / Left Stick
- **Jump / Double Jump / Ledge Mantle**: `Space` / `A`
- **Paint / Thinner**: `Q` / `E` (or Right / Left Triggers)
- **Spin Attack**: `F` / `X`
- **Interact**: `G` / `A`
- **Sketches**: `1` Watch (Time-Slow), `2` Anvil (Crush), `3` TV (Enemy Distraction)
- **Recenter Camera**: `C` / Left Bumper
- **Pause Menu**: `Esc` / Start
- **Engine Settings & Save Slots**: `F10`

## 16-Player Online Co-op Multiplayer

- Press **`F9`** to open the Multiplayer menu.
- Choose your **Username** and pick any of the **16 unique Mickey pants colors** (matching your overhead username and chat color).
- Click **Host Online Game (Up to 16)** to create a Room Code (e.g. `BLOT-7K3P`) — **zero port forwarding required**. Share the Room Code or click **Copy Discord Invite** so friends can join with one click.
- **Host-Authoritative Progression**: The host controls level and world progression; mid-level joiners automatically sync globals, quests, painted/thinned geometry, doors/platforms, and enemy/boss states.
- **Text Chat**: Press `T` to type, `Enter` to send.
- **3D Proximity Voice Chat**: Hold `V` (Push-to-Talk) or enable Open Mic in the `F9` panel.

## Updates & Diagnostics

Blotworx checks GitHub for stable updates at launch while preserving your imported files and saves. If the engine ever encounters an unexpected issue, use **Save diagnostic report** or run `Blotworx.exe --support-report` from a terminal; logs are stored under `%LOCALAPPDATA%\Blotworx Engine`.
