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
| `saves.profiles` | Host / Fleet | List discrete save profiles (`owner`, `friend-*`, `coop-*`) & revision state |
| `saves.switch_profile` | Local / Fleet | Pre-swap snapshot + conflict check + atomic switch to target profile |
| `saves.sync` | Fleet / Scoped | Push/pull non-Steam-cloud save snapshot for one isolated profile |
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
```

---

## 7. Security & Testing Guardrails

- **Canonical path containment**: Every catalog, chunk, save, and invite request canonicalizes paths and rejects any `..` traversal, absolute path override, or symlink escape outside configured roots.
- **No accidental exposure**: Never expose catalog entries marked `private_fleet_only` or `hidden` on `/invite/<token>`. Never commit game binaries, saves, or invite tokens to Git.
- **Mock test suite (`hrpc-hal-mock`)**:
  - Verifies `role = "client"` refuses all `library.host` / `invites.*` calls.
  - Verifies `skip_verified_steam_cloud = true` skips Steam Cloud titles.
  - Verifies atomic pre-swap save backup + conflict refusal on diverging concurrent saves.
  - Verifies `HRPC-Drop v1` token scoping (blocks access to `owner` profile, other catalog entries, and all `/hrpc/v1/*` admin routes).
  - Verifies sneakernet export → offline apply → online delta top-up produces identical `MP-XXXX-XXXX` parity fingerprint.
