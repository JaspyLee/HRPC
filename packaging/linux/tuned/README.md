# Optional Bazzite / Fedora Atomic Thermal-Envelope Setup

All templates install strictly into `/etc/` (preserved across `rpm-ostree` / Bazzite updates) — never into `/usr`.

## Option A — Unprivileged Live Sliders + Direct RAPL CPU Wattage (`udev` + `tmpfiles.d`)
Grants group `wheel` access to Intel RAPL (`energy_uj` read + PL1/PL2 write), dynamic `TCC Offset` write, and `intel_pstate` ceiling controls so `hrpc-ui-glass` and `hrpcctl` work unprivileged and `hrpc-mod-power` upgrades from `Fuzzy Inferred` to exact RAPL watts:

```bash
sudo cp packaging/linux/99-hrpc-thermal.rules /etc/udev/rules.d/
sudo cp packaging/linux/hrpc-thermal.conf /etc/tmpfiles.d/
sudo udevadm control --reload-rules && sudo udevadm trigger
sudo systemd-tmpfiles --create /etc/tmpfiles.d/hrpc-thermal.conf
```

*(Note: verify `TCC Offset` index if setting it in `tuned` — HRPC itself always discovers `TCC Offset` dynamically by `type`.)*

## Option B — Root-Managed `tuned` Presets (Zero Custom Root Daemon)
Reuses Bazzite's existing `tuned` + `tuned-ppd` service to apply PL1/PL2 + `intel_pstate` caps atomically whenever HRPC switches `silent` / `balanced` / `turbo`:

```bash
sudo cp -r packaging/linux/tuned/hrpc-{silent,balanced,turbo} /etc/tuned/profiles/
# Then update [profiles] in /etc/tuned/ppd.conf:
#   power-saver=hrpc-silent
#   balanced=hrpc-balanced
#   performance=hrpc-turbo
sudo systemctl restart tuned tuned-ppd
```
