# `hrpc-mod-library` — Classified Folder Catalog, Discrete Save Profiles & Invite/Sneakernet Sync

**An opt-in, vendor-agnostic HRPC module for classifying and hosting folder/game libraries on a strictly designated host node, managing isolated multi-user save profiles for non-Steam-cloud titles, transferring deltas across your HRPC fleet, and sharing multiplayer folder trees with invited friends (without HRPC installed) over Internet or Sneakernet.**

---

## 1. Design Goals & Strict Host-Scoping

1. **Explicit Role Separation (`role = "host"` vs `role = "client"`)**:
   - `library_host` defaults to **`false`** (`role = "client"`) everywhere.
   - Only an explicitly designated host node serves the classified folder catalog, authoritative save-profile vault, `HRPC-Drop` invite WebUI, and sneakernet bundles.
   - In the reference fleet, **only `pc-9800x3d-5070`** runs `role = "host"`; `pc-i7-8700-4060`, `rog-ally-x`, `rog-flow-z13`, and `mac-mini-m4` strictly run as `client` nodes (never duplicating or re-hosting the catalog).
2. **Classified Folder Catalog**:
   - User-defined roots organized into explicit categories (e.g., `standalone`, `multiplayer_pack`, `mods`, `emulators`, `tools`).
   - Every catalog entry carries an explicit `share_policy`:
     - `private_fleet_only` — visible and transferable only to authenticated HRPC peers.
     - `invite_allowed` — eligible to be attached to scoped, expiring friend invite tokens (`HRPC-Drop v1`).
     - `hidden` — indexed locally only; never exposed over mesh or invite WebUI.
   - Content-addressed **4 MiB `BLAKE3` chunk manifests** enable deduplicated storage, instant verification, and resumable delta transfers.
3. **Zero Bloat & Dual-Slot Safe**:
   - Runs as bounded async streaming tasks inside `hrpcd` (zero temp-file explosion, zero GUI dependencies).
   - Active transfers and manifest indexes flush cleanly during `hrpc-edge` A/B slot cutovers and resume seamlessly from chunk checkpoints.

---

## 2. Discrete Save Profiles & Non-Steam-Cloud Savegame Sync

Designed specifically for **non-Steam-cloud capable games**, standalone/DRM-free titles, modded setups, and emulator saves — keeping personal saves strictly separated from friends/guests.

### Profile Isolation
```text
<save_vault_dir>/
├── profiles/
│   ├── owner/
│   │   └── <title_id>/          # Current canonical snapshot + manifest.json
│   ├── friend-<id>/
│   │   └── <title_id>/          # Completely isolated guest/friend save slot
│   └── coop-<group>/
│       └── <title_id>/          # Optional shared co-op campaign/world save
└── generations/
    └── <profile_id>/<title_id>/<timestamp>_<blake3_short>/   # Automatic pre-swap backups
```

### Core Guarantees
- **Steam Cloud Exclusion (`skip_verified_steam_cloud = true`)**: Automatically skips titles flagged/detected as having verified Steam Cloud sync (with explicit per-title include/exclude overrides) so HRPC never races or conflicts with Steam Cloud.
- **Atomic Profile Switching**: Before activating a different profile on a machine (e.g., switching a secondary PC from `owner` → `friend-alex`), HRPC:
  1. Verifies the target game process is not running.
  2. Writes a full pre-swap snapshot into `generations/`.
  3. Checks revision numbers / `BLAKE3` hashes for concurrent edits (surfaces a conflict instead of silently clobbering newer saves).
  4. Atomically swaps in the selected profile's files.
- **Cross-OS Save Path Templates**: Maps each `<title_id>` cleanly across OS targets:
  - **Windows**: `%APPDATA%`, `%LOCALAPPDATA%`, `%USERPROFILE%\Documents`, `%USERPROFILE%\Saved Games`, game root.
  - **Linux / Proton**: `$XDG_DATA_HOME`, `$XDG_CONFIG_HOME`, Steam `compatdata/<appid>/pfx/drive_c/...`.
  - **macOS**: `~/Library/Application Support/...`, `~/Documents/...`.
- **Optional `ludusavi` Interop**: Can reuse `ludusavi` manifest definitions or wrap `ludusavi` snapshots via `hrpc-mod-ops` while adding discrete multi-user profile isolation on top.

---

## 2.5 Per-Emulator Save Sync Engine (`EmulatorAdapter`)

Declarative per-emulator adapters normalize save layouts across **Windows**, **Linux** (native + Flatpak/SteamOS), and **macOS**, mapping cleanly into discrete `owner` / `friend-<id>` / `coop-<group>` profiles without overwriting guests or mixing incompatible emulator builds.

| Emulator | Native Save Layout (Relative to Emulator Data Dir) | Granularity & Notes | Optional Extras (Opt-In) |
| :--- | :--- | :--- | :--- |
| **PCSX2** | `memcards/` (**prefer Folder Memory Cards** per title) | Locks/warns on shared `.ps2` card images to prevent whole-card overwrites | `sstates/`, `cheats/`, `textures/` (`overlay:hd_textures`) |
| **DuckStation** | `memcards/` (per-game `.mcd` cards) | Clean per-title isolation across OSes | `savestates/`, `cheats/`, `textures/` |
| **Dolphin** | `GC/` (**prefer GCI Folder mode**) + `Wii/title/` | Per-game `.gci` syncs cleanly without touching unrelated GameCube saves | `StateSaves/`, `Load/Textures/` |
| **RPCS3** | `dev_hdd0/home/<user_id>/savedata/<TITLE_ID>/` | Maps `<user_id>` cleanly per profile (`owner` vs `friend-<id>`) | `trophy/` (optional) |
| **PPSSPP** | `PSP/SAVEDATA/<TITLE_ID>/` | Portable across Windows/Linux/macOS | `PSP/PPSSPP_STATE/`, `PSP/TEXTURES/` |
| **Xenia / Canary** | `content/<XUID>/<TITLE_ID>/` | Maps `<XUID>` per discrete profile | Patches/config overlays |
| **Switch (Ryujinx / Eden / Citron / Sudachi)** | `bis/user/save/<save_id>/` (title + user profile UUID) | Discrete user profile mapping avoids cross-player clobbering | `mods/`, `cheats/` |
| **Flycast / Redream** | `data/vmu_save_*.bin` (per-game VMU preferred) | Per-game VMU isolation | `savestates/` |
| **Cemu** | `mlc01/usr/save/<title_id>/` | Per-title + user slot isolation | `graphicPacks/` (config excluded per host) |
| **Azahar / Citra** | `sdmc/Nintendo 3DS/<id0>/<id1>/title/` | Clean title-ID mapping | `states/`, `textures/` |
| **RetroArch** | `saves/<core>/*.srm` | Portable SRAM/battery saves across cores & OSes | `states/<core>/`, `cheats/` |

### Native Saves vs. Save States
- **Native battery/memory-card saves** sync by default and are portable across OSes and emulator updates.
- **Save states are OFF by default (`sync_savestates = false`)**. When explicitly opted in, every state carries a metadata tag `(emulator_id, emulator_version, core_hash)`. HRPC refuses or warns before restoring a state generated by a mismatched emulator/core build.

### Discrete Friend Profiles Per Emulator
- Each friend profile (`friend-<id>`) receives isolated per-emulator memory cards, RPCS3 `home/<user_id>`, Xenia `XUID`, or Switch user UUIDs so local guests and remote co-op players never touch `owner` saves.

---

## 2.6 PC Gaming & Multi-Device Quality-of-Life Features

1. **Per-Host Graphics & Display Config Isolation**:
   - Stores machine-specific settings under `host_overrides/<node_id>/` and honors `sync_exclude_globs`.
   - RTX 5070 Ti 4K/HDR settings, RTX 4060 settings, ROG Ally X 1080p/Linux settings, and Flow Z13 settings stay isolated per machine while saves and multiplayer mods remain 100% synced.
2. **Save Corruption Guard (`saves.audit`)**:
   - Checks non-zero file sizes, expected directory presence, and known magic headers (`.mcd`, `.ps2`, `.gci`, SQLite/ZIP, etc.).
   - Refuses to overwrite a healthy remote save with a **0-byte**, truncated, or malformed post-crash local save — preserving the previous healthy generation and alerting the user.
3. **24/7 Asynchronous Save Relay Spool (`save_relay_spool`)**:
   - An always-on low-power peer (e.g., `mac-mini-m4`) can optionally host a tiny (megabytes-only) encrypted **save-only relay spool**.
   - When portable nodes (`rog-ally-x`, `rog-flow-z13`) finish playing while `pc-9800x3d-5070` is asleep, they push save deltas to the spool; when `pc-9800x3d-5070` wakes, it automatically drains, audits, and commits them to the authoritative vault.
   - **Strictly saves-only** — relay nodes never expose or host game libraries.
4. **Pre-Launch / Post-Exit Auto-Sync Wrapper (`hrpcctl run`)**:
   - Optional zero-bloat launcher wrapper (`hrpcctl run <title_id> --profile <p> -- <cmd>`):
     1. Pulls latest save delta for `<profile>` (checks host first, then `save_relay_spool`).
     2. Verifies `MP-XXXX-XXXX` parity when launching multiplayer packs.
     3. Optionally switches `hrpc-mod-tuning` profile (e.g., `turbo`/`balanced`) and triggers `hrpc-mod-av` display/TV wake.
     4. On process exit, runs `saves.audit` and pushes updated saves (or spools asynchronously if host is asleep).
5. **Tagged Optional Overlays & Cross-GPU Shader-Cache Exclusion**:
   - Catalog entries support optional overlay tags: `overlay:hd_textures`, `overlay:cheats`, `overlay:mp_mods`, and `overlay:input_profiles` (keyed by controller family: `dualsense`, `xbox`, `handheld`, `kbm`). Handhelds can set `skip_tags = ["hd_textures"]` to skip bulky 4K packs while preserving save and multiplayer parity.
   - **GPU shader caches are strictly excluded from cross-device sync** (`exclude_shader_caches = true`). Optional local-only cache backups are keyed strictly by `(node_id, gpu_id, driver_ver)`.
6. **Multiplayer Readiness & Emulator Netplay Card (`/invite/<token>`)**:
   - Displays `MP-XXXX-XXXX` parity badge, optional **`netplay_version_lock`** (exact emulator + core build check), invite-scoped session info, and optional friend save-sync toggle.
7. **Optional Screenshot / Capture Bridge**:
   - Watches configured PC/emulator capture folders and optionally publishes new screenshots/clips into `hrpc-mod-assets` for instant browsing in the Liquid Glass web gallery.

---

## 2.7 Quorum Consensus & New-Game / Progress-Regression Safety Engine

To prevent corruption, clock-skew mistakes, or fresh "New Game" saves from wiping higher-progress saves, **automatic save promotion enforces both active multi-node quorum and a 4-layer progress guard**.

### Minimum Active Quorum (`min_sync_peers = 2`, `require_quorum_agreement = true`)
- **Active Peer Rule**: Automatic save promotion/overwrite executes **only when at least 2 HRPC machines are powered on, actively syncing, and agree on the newest save** via signed `SaveVote` headers.
- **`SaveVote` Payload** (never relies on raw wall-clock `mtime` alone):
  - Identity: `(profile_id, title_id, emulator_id)`
  - Causal lineage: `parent_revision_hash` + monotonic `revision_seq` + `content_blake3`
  - Progress telemetry: `file_count`, `total_bytes`, `non_zero_entropy_bytes`, `occupied_blocks` (for memcards/VMUs), `cumulative_playtime_secs`, and sanity-checked `mtime_utc`
- **Single-Node Behavior (`< 2` active peers)**: Automatic sync defers cleanly with status **`DeferredWaitingForQuorum`**, snapshots the local save into `generations/`, and never overwrites any remote vault state.
- **Disagreement / Divergent Branches**: If ≥ 2 active peers disagree (divergent `parent_revision_hash`, conflicting offline edits, or clock skew), automatic overwrite halts and preserves **both** copies under `conflicts/<timestamp>_<node_id>/` for manual resolution.
- **Relay Spool Quorum**: When `pc-9800x3d-5070` is asleep, `portable_node + mac-mini-m4` (2 active peers) may agree to **stage** an encrypted save delta into `save_relay_spool`. Authoritative promotion inside `pc-9800x3d-5070`'s vault still waits until `pc-9800x3d-5070` wakes and forms a live `≥ 2`-peer quorum with another active node.

### 4-Layer New-Game & Progress-Regression Guard (`ProgressGuard`)
1. **First-Boot New-Game Signature Monitor (`FirstBootBaseline`)**:
   - **Zero-Overhead Activation**: Activates automatically when a game or emulator boots for the **first time** (into a fresh/unbaselined save directory) and goes completely dormant once the title's baseline signature is learned.
   - **Observation (`baselines/<title_id>.json`, synced as tiny fleet metadata)**: Watches initial save creation for `first_boot_observe_secs` (default **`120 s`** or until initial menu/save writes settle) and records:
     - Created relative file paths and filename patterns.
     - Exact file sizes and `BLAKE3` hashes (catches deterministic blank templates/memcards byte-for-byte).
     - Fuzzy init signature (tolerant of embedded timestamps/UUIDs): file count, byte-size bounds, non-zero/compressed entropy, volatile header offset mask, and occupied memcard blocks / initial SQLite row counts.
   - **Immutable First-Boot `.bkp` Fallback Archive (`baselines/<title_id>.bkp`)**:
     - Captured immediately after clean first-boot exit and **strictly BEFORE** `SaveRedirector` or any sync/profile swap touches the files.
     - Stored as a **write-once, compressed `tar+zstd` archive** preserving the exact untouched directory hierarchy (including empty subdirectories and timestamps/metadata), with its `BLAKE3` digest recorded inside `baselines/<title_id>.json`.
     - **Never overwritten** by subsequent syncs or profile switches (and compresses down to kilobytes for typical blank templates/memcards). Serves three purposes:
       1. Non-manipulated structural fallback if bugs arise or a game's new-save creation fails.
       2. Clean, verified seed when initializing fresh `friend-<id>` profiles or repairing broken/empty save directories.
       3. Ground-truth reference for recomputing `FirstBootBaseline` heuristics in future HRPC releases.
   - **Strict Empty-Directory Acceptance Rule**:
     - Candidate matches `FirstBootBaseline` **AND** target vault/profile directory **already contains an older save** (`target_empty == false`): **BLOCK (`MatchedFirstBootBaseline`)** and move the fresh save to `quarantine/` — **never** replace the older save, even if its timestamp is newer.
     - Candidate matches `FirstBootBaseline` **AND** target directory **is already empty** (`target_empty == true`): **ALLOW** it to seed revision 1 cleanly once the `≥ 2`-node active quorum agrees.
     - Once gameplay progresses past the baseline signature with valid `parent_revision_hash` lineage, normal 2-node quorum sync proceeds automatically.
2. **Causal Lineage Check**: A candidate save with a missing, blank, or stale `parent_revision_hash` relative to the known fleet head is immediately flagged **`PotentialNewGameOverwrite`** and blocked from auto-overwrite.
3. **Universal Structural & Entropy Heuristics**: Blocks auto-overwrite when:
   - Save file or slot count drops unexpectedly compared to the current head.
   - Non-zero / compressed payload entropy shrinks by more than **`max_entropy_drop_pct`** (default **`25%`** — catches freshly initialized, zeroed, or starter saves inside fixed-size container files).
   - A short local play session (`< min_session_secs_for_reset`, default **`180 s`**) attempts to replace a save carrying substantially higher cumulative playtime.
4. **Pluggable `ProgressInspector` Trait**: Format-aware inspectors extract concrete progress metrics where supported:
   - Emulator memory cards (`.mcd`, `.ps2`, `.gci`, VMU): occupied block count & non-empty directory entries.
   - SQLite save databases: table row counts / schema checksum.
   - JSON / ZIP save bundles: entry counts, unlocked keys, optional per-title playtime/chapter extractors.

### Non-Destructive Quarantine & Resolution
- Flagged fresh/new-game or lower-progress saves are **never deleted** — they are moved cleanly into `quarantine/<profile>/<title>/<timestamp>/`.
- The operator resolves in `hrpc-web` or via `hrpcctl saves resolve` by choosing one of:
  1. **Restore higher-progress fleet save locally** *(recommended default)*.
  2. **Fork** the new-game save into a fresh discrete profile (e.g., `owner-run2` or `friend-<id>`).
  3. **Force-replace** explicitly with `--confirm-progress-reset` *(never automated)*.

---

## 2.8 Automatic Central Save Redirection (`SaveRedirector`)

When the first-boot save sniffer detects a brand-new leaf save directory created by a game or emulator, `SaveRedirector` transparently centralizes the files while keeping every expected default OS/game path intact via symlinks or NTFS directory junctions.

### Sniffer-Triggered Lifecycle
1. **Detect & Baseline**: First-boot sniffer identifies the newly created leaf save folder and captures `FirstBootBaseline` (Section 2.7).
2. **Wait for Clean Process Exit**: Never moves or replaces a directory while the game or emulator is still running or holding open file handles.
3. **Capture Immutable `baselines/<title_id>.bkp` Untouched**: Writes the write-once compressed `tar+zstd` fallback archive (`BLAKE3`-verified) **before** any move, link, sync, or profile swap touches the folder.
4. **Protected Shared-Parent Guard**: Refuses to redirect shared OS/user roots (`%APPDATA%`, `%LOCALAPPDATA%`, `Documents`, `My Games`, `Saved Games`, `$XDG_DATA_HOME`, `~/Library/Application Support`); redirects **only the leaf title-specific save directory**.
5. **Centralize + Redirect**:
   - Moves the new leaf folder into `<central_save_root>/profiles/<active_profile>/<title_id>/`.
   - If a veteran save **already exists** centrally under that profile, honors the `FirstBootBaseline` empty-directory rule — quarantines the fresh init files instead of overwriting!
   - Creates a native OS redirect at the game's original default path pointing to the centralized target so games, launchers, emulators, and mods keep seeing their expected default path.
   - Records a reversible manifest entry in `<central_save_root>/redirects.json` (`original_path`, `canonical_target`, `link_kind`, `title_id`, `created_at`).

### Cross-Platform OS Redirect Mechanics
| OS / Runtime | Default Redirect Mechanism (`redirect_mode = "auto"`) | Privilege & Sandbox Handling |
| :--- | :--- | :--- |
| **Windows** | **NTFS Directory Junction** (`IO_REPARSE_TAG_MOUNT_POINT`) | Works **unprivileged** — no UAC/admin or Developer Mode required. Optional `redirect_mode = "symlink"` uses `IO_REPARSE_TAG_SYMLINK`. |
| **Linux / SteamOS / Proton** | POSIX `symlink(2)` | Verifies **Flatpak / Steam Pressure-Vessel (`STEAM_COMPAT_MOUNTS`)** sandbox visibility before linking; falls back automatically to `copy_only` with a warning if sandboxed. |
| **macOS** | POSIX `symlink(2)` | Verifies **App Sandbox / TCC** access before linking; falls back automatically to `copy_only` for restricted `~/Library/Containers/` apps. |

### Zero-Copy Profile Switching & Self-Heal
- **Instant Profile Swap**: Switching `owner` ↔ `friend-<id>` writes a pre-swap safety snapshot, verifies the process is closed, and atomically retargets the junction/symlink in milliseconds (zero multi-GB file copies).
- **Patch / Reinstall Self-Heal**: If a game update deletes the redirect and creates a fresh physical folder at the default path, `FirstBootBaseline` + `ProgressGuard` protects the centralized veteran save and prompts/offers clean re-attachment.
- **Fully Reversible**: `saves.unredirect` cleanly removes the redirect and restores a standard physical directory at the default path with zero data loss.

---

## 3. Fleet Inter-Network Transfer (`HRPC-Delta`)

For machines running HRPC (`pc-9800x3d-5070` ↔ `pc-i7-8700-4060`, `rog-ally-x`, `rog-flow-z13`, `mac-mini-m4`):
- Uses `hrpc-mesh` HTTP/2 TLS binary blob streams (`GET/PUT /hrpc/v1/blob/<blake3>`).
- Compares local `ChunkManifest` against host `ChunkManifest` and transfers **only missing or changed 4 MiB chunks** (ideal for modpack updates, hotfixes, and save deltas).
- Parallel bounded-RAM streaming, automatic resume on dropped Wi-Fi/Tailscale, and full tree `BLAKE3` verification before atomic commit.

---

## 4. Zero-Client Protocol (`HRPC-Drop v1`) & Invite-Only WebUI

Enables **anyone you invite** — on **Internet** or **Sneakernet** — to recreate an exact folder structure and sync mods/patches **without installing HRPC**.

### Strict Sandbox Isolation (`/invite/<token>`)
- The Invite Portal runs on a strictly isolated route namespace (and optional separate port/reverse-proxy path), **completely walled off** from private `hrpc-web`, hardware tuning, energy, LoRa, workload, and admin RPCs.
- Each cryptographic invite token scopes:
  - Exact allowed catalog entry IDs (read-only; only entries marked `share_policy = "invite_allowed"`).
  - Optional assigned friend save profile ID (`friend-<id>`, read/write *only* for that profile — zero access to `owner` or other friends' saves).
  - Expiry TTL, optional max downloads / rate limit, optional passphrase, and instant one-click revocation.
- **`invite_portal.enabled` defaults to `false`** until explicitly enabled by the host operator.

### Three Transfer Modes (Pick Per Device / Link)
1. **Mode 1 — Browser-Native Folder Sync (Zero Install)**:
   - Uses Chromium's **File System Access API** + Web Worker `BLAKE3` hasher.
   - Friend selects a destination folder in their browser → page fetches `SyncManifest` → hashes local files in parallel → downloads **only missing/changed chunks** over HTTP Range/chunk endpoints → writes exact directory tree in place and cleans stale files (with confirmation).
2. **Mode 2 — Universal Fallback (Any Browser / Safari / Firefox / CLI)**:
   - **On-the-fly streaming uncompressed `.tar`/`.zip`** straight from disk (zero temp archive bloat on the host), OR
   - Generated single-file manifest sync script (`sync.ps1` for Windows, `sync.sh` for Linux/macOS, or optional tiny static `hrpc-fetch` helper) that verifies every `BLAKE3` checksum and supports resuming.
3. **Mode 3 — Sneakernet Bundle (Offline USB / SSD + Hybrid Internet Top-Up)**:
   - `sneakernet.export` writes the selected catalog entry (mirrored folder tree or deduplicated chunk store) plus:
     - `.hrpc-sneakernet/manifest.json` (full tree + chunk `BLAKE3` hashes + `MP-XXXX-XXXX` fingerprint)
     - Standalone offline verify/apply scripts (`apply.ps1`, `apply.sh`)
     - Optional pre-seeded friend save profile snapshot
   - Friend copies the bulk payload offline via USB drive/SSD, then optionally opens their invite link over the internet later to **delta-sync only new patches/mods + their friend save profile** without re-downloading gigabytes.

### Multiplayer Parity Fingerprint (`MP-XXXX-XXXX`)
- Every catalog entry computes a deterministic Merkle root over **code/asset/mod/config files only** (explicitly excluding user-local saves, logs, and display/audio settings).
- Both the HRPC host UI and the friend's Invite WebUI display a clear **`PARITY MATCH: MP-8F3A-2C91`** badge (or list the exact mismatched/missing files) so everyone launches multiplayer in lockstep.

---

## 5. RPC Surface

| Method | Role / Scope | Description |
| :--- | :--- | :--- |
| `library.catalog` | Host / Fleet | List classified folders visible to caller (respecting `share_policy`) |
| `library.manifest` | Host / Fleet | Fetch full `ChunkManifest` + `MP-XXXX-XXXX` parity fingerprint |
| `library.sync_pull` | Client / Fleet | Pull delta chunks from host into a local target folder via `HRPC-Delta` |
| `library.overlay_sync` | Client / Fleet | Sync tagged optional overlays (`hd_textures`, `cheats`, `input_profiles`) respecting `skip_tags` |
| `saves.profiles` | Host / Fleet | List discrete save profiles (`owner`, `friend-*`, `coop-*`) & revision state |
| `saves.switch_profile` | Local / Fleet | Pre-swap snapshot + conflict check + atomic switch to target profile |
| `saves.sync` | Fleet / Scoped | Push/pull non-Steam-cloud save snapshot for one isolated profile (with relay-spool fallback) |
| `saves.audit` | Local / Host | Run corruption guard checks (0-byte, truncation, magic headers, revision drift) |
| `saves.quorum_status` | Local / Fleet | Show active syncing peers, `SaveVote` agreement state, or `DeferredWaitingForQuorum` reason |
| `saves.vote` | Fleet | Exchange signed `SaveVote` header (lineage, entropy, occupied blocks, playtime) for quorum consensus |
| `saves.resolve` | Host / Local | Resolve conflicted or quarantined saves (`restore_head`, `fork_profile`, or explicit `--confirm-progress-reset`) |
| `saves.baseline` | Local / Host | Inspect, re-learn, or clear a title's learned `FirstBootBaseline` new-game signature |
| `saves.restore_baseline_bkp` | Local / Host | Extract `BLAKE3`-verified `baselines/<title_id>.bkp` into an empty/broken target dir or new profile (snapshots existing files to `generations/` first; never silently overwrites veteran progress) |
| `saves.redirects` | Local / Fleet | List and health-check all active central save redirects (`redirects.json`, link validity, sandbox status) |
| `saves.unredirect` | Local | Reversibly remove a junction/symlink and restore a physical save directory at the default path |
| `emulators.list` | Local / Fleet | Enumerate detected emulator adapters, versions, core hashes, and save-card modes |
| `emulators.sync` | Client / Fleet | Sync per-emulator native saves (and version-tagged save states if opted in) |
| `invites.create` | Host Admin | Issue scoped, expiring `HRPC-Drop v1` invite token |
| `invites.list` | Host Admin | List active/expired invites, usage stats, assigned profile |
| `invites.revoke` | Host Admin | Immediately invalidate an invite token |
| `sneakernet.export` | Host Admin | Write mirrored/chunked bundle + offline manifest & apply scripts to a drive |
| `sneakernet.verify` | Any | Verify a sneakernet bundle's tree and compute diff vs latest host manifest |

---

## 6. Configuration Schema (`[modules.library]`)

```toml
[modules.library]
enabled = false
role = "client"                  # "host" (exclusive library owner) | "client"
library_host = false             # Must be explicitly true ONLY on the designated host node
host_peer = ""                   # Optional preferred host peer name (auto-discovers `library:host`)
chunk_size_kb = 4096             # 4 MiB BLAKE3 content-addressed chunks
skip_verified_steam_cloud = true
save_vault_dir = ""              # Local dir for profiles/ & generations/
default_profile = "owner"

# Example classified folder root (host only)
# [[modules.library.catalog_roots]]
# id = "coop-pack"
# category = "multiplayer_pack"  # "standalone" | "multiplayer_pack" | "mods" | "emulators" | "tools"
# path = "/path/to/pack"
# share_policy = "invite_allowed" # "private_fleet_only" | "invite_allowed" | "hidden"
# parity_exclude = ["saves/**", "logs/**", "*.local.ini", "settings.json"]

[modules.library.invite_portal]
enabled = false                  # Safety default: public/invite portal off until opted in
route_prefix = "/invite"
max_concurrent_streams = 4
allow_friend_save_upload = false
default_ttl_hours = 24
default_max_downloads = 5

[modules.library.sneakernet]
export_format = "mirror"         # "mirror" (ready-to-copy tree) | "chunked" (dedup store)
include_offline_scripts = true

[modules.library.save_sync]
corruption_guard = true          # Refuse to overwrite healthy saves with 0-byte/truncated files
min_sync_peers = 2               # Require >= 2 powered-on, actively syncing peers before auto-promotion
require_quorum_agreement = true  # Peers must agree on lineage & newest revision (never mtime alone)
progress_guard = true            # Detect & block fresh/new-game saves from wiping higher-progress saves
first_boot_monitor = true        # Learn each title's new-game save signature on first boot (empty target only)
first_boot_observe_secs = 120    # Window to capture fresh save-creation behavior before going dormant
first_boot_bkp_archive = true    # Write-once compressed untouched baseline archive (baselines/<title_id>.bkp)
first_boot_bkp_compression = "zstd" # "zstd" (tar+zstd)
max_entropy_drop_pct = 25.0      # Flag fixed-size containers whose non-zero/compressed payload shrinks >25%
min_session_secs_for_reset = 180 # Block <3 min sessions from replacing high-playtime saves automatically
quarantine_on_regression = true  # Move flagged saves to quarantine/ instead of deleting or overwriting
auto_redirect_new_saves = true   # Centralize new leaf save dirs & link back at expected default path
central_save_root = ""           # Central vault root (defaults to save_vault_dir when empty)
redirect_mode = "auto"           # "auto" (NTFS junction on Win / symlink on Linux & macOS) | "symlink" | "copy_only"
save_relay_spool = false         # Set true ONLY on always-on low-power relay peer (saves only, never game files)
relay_spool_peer = "auto"        # Auto-discover peer advertising `library:save_relay_spool` when host sleeps
host_config_isolation = true     # Keep graphics/display configs isolated in host_overrides/<node_id>/
exclude_shader_caches = true     # Strictly exclude GPU shader caches from cross-device sync

[modules.library.emulators]
enabled = true
sync_savestates = false          # Safety default: native SRAM/memory-card saves only
prefer_folder_memcards = true    # Warn on shared .ps2 / raw GC memory-card images
adapters = ["pcsx2", "duckstation", "dolphin", "rpcs3", "ppsspp", "xenia", "switch", "flycast", "cemu", "citra", "retroarch"]

[modules.library.overlays]
skip_tags = []                   # e.g. ["hd_textures"] on handhelds to save SSD space
```

---

## 7. Security & Testing Guardrails

- **Canonical path containment**: Every catalog, chunk, save, and invite request canonicalizes paths and rejects any `..` traversal, absolute path override, or symlink escape outside configured roots.
- **No accidental exposure**: Never expose catalog entries marked `private_fleet_only` or `hidden` on `/invite/<token>`. Never commit game binaries, saves, or invite tokens to Git.
- **Mock test suite (`hrpc-hal-mock`)**:
  - Verifies `role = "client"` refuses all `library.host` / `invites.*` calls.
  - Verifies `skip_verified_steam_cloud = true` skips Steam Cloud titles.
  - Verifies atomic pre-swap save backup + conflict refusal on diverging concurrent saves.
  - Verifies `corruption_guard` rejects 0-byte and truncated `.mcd`/`.ps2`/`.gci` saves without clobbering healthy remote snapshots.
  - Verifies single-node sync defers cleanly (`DeferredWaitingForQuorum`) when `< 2` active peers are reachable.
  - Verifies 2-node active quorum agreement commits cleanly, while divergent `parent_revision_hash` votes preserve both copies under `conflicts/`.
  - Verifies first-time boot into an empty save directory records `FirstBootBaseline` and allows seeding revision 1 under 2-node quorum when target is empty.
  - Verifies `baselines/<title_id>.bkp` is captured untouched prior to redirection, passes `BLAKE3` integrity verification, remains immutable across subsequent syncs/profile swaps, and restores the exact directory structure (including empty subdirectories) via `saves.restore_baseline_bkp`.
  - Verifies a fresh/new-game save matching `FirstBootBaseline` is blocked (`MatchedFirstBootBaseline`) and quarantined when the target directory already holds an older save, even with a newer timestamp.
  - Verifies `SaveRedirector` waits for clean process exit, refuses protected shared parent dirs (`%APPDATA%`, `Documents`, `My Games`, `$XDG_DATA_HOME`), creates redirects logged in `redirects.json`, falls back to `copy_only` for blocked sandboxes, and restores cleanly via `saves.unredirect`.
  - Verifies `ProgressGuard` flags fresh/new-game, empty-memcard, and >25% entropy-drop saves as `PotentialNewGameOverwrite` and moves them to `quarantine/` without wiping higher-progress saves.
  - Verifies save-state sync refuses mismatched `(emulator_id, emulator_version, core_hash)` tags.
  - Verifies per-host graphics overrides remain untouched during save/modpack sync and shader caches are excluded.
  - Verifies asynchronous `save_relay_spool` queues encrypted save deltas while host is offline and drains cleanly on host wake.
  - Verifies `HRPC-Drop v1` token scoping (blocks access to `owner` profile, other catalog entries, and all `/hrpc/v1/*` admin routes).
  - Verifies sneakernet export → offline apply → online delta top-up produces identical `MP-XXXX-XXXX` parity fingerprint.
