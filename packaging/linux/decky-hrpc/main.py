import json
import urllib.request
from typing import Any, Dict, List, Optional

try:
    import decky
except ImportError:
    class _FallbackLogger:
        def info(self, msg: str) -> None:
            print(f"[INFO] {msg}")

        def warning(self, msg: str) -> None:
            print(f"[WARN] {msg}")

        def error(self, msg: str) -> None:
            print(f"[ERR] {msg}")

    class _FallbackDecky:
        logger = _FallbackLogger()

    decky = _FallbackDecky()  # type: ignore

HRPC_CALL_URL = "http://127.0.0.1:7472/hrpc/v1/call"
HRPC_EDGE_SWAP_URL = "http://127.0.0.1:7472/edge/v1/swap"


def _hrpc_post(url: str, payload: Dict[str, Any], timeout: float = 4.0) -> Dict[str, Any]:
    body = json.dumps(payload).encode("utf-8")
    req = urllib.request.Request(
        url,
        data=body,
        headers={"Content-Type": "application/json"},
        method="POST",
    )
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            return json.loads(resp.read().decode("utf-8", errors="replace"))
    except Exception as e:
        return {"ok": False, "error": f"HRPC unreachable: {e}"}


def _hrpc_call(method: str, params: Optional[Dict[str, Any]] = None, timeout: float = 4.0) -> Dict[str, Any]:
    return _hrpc_post(
        HRPC_CALL_URL,
        {
            "target": "local",
            "method": method,
            "params": params or {},
        },
        timeout=timeout,
    )


class Plugin:
    async def _main(self) -> None:
        decky.logger.info("HRPC Handheld Decky bridge loaded")

    async def _unload(self) -> None:
        decky.logger.info("HRPC Handheld Decky bridge unloaded")

    async def get_state(self) -> Dict[str, Any]:
        return _hrpc_call("ops.decky_state")

    async def set_mode(self, mode: str) -> Dict[str, Any]:
        return _hrpc_call("tuning.set_mode", {"mode": mode})

    async def set_tdp(
        self,
        spl_w: int,
        sppt_w: Optional[int] = None,
        fppt_w: Optional[int] = None,
    ) -> Dict[str, Any]:
        params: Dict[str, Any] = {"spl_w": int(spl_w)}
        if sppt_w is not None:
            params["sppt_w"] = int(sppt_w)
        if fppt_w is not None:
            params["fppt_w"] = int(fppt_w)
        return _hrpc_call("tuning.set_tdp", params)

    async def set_turbo_options(
        self,
        turbo_full_constant: Optional[bool] = None,
        smu_unlock_tdp: Optional[bool] = None,
    ) -> Dict[str, Any]:
        params: Dict[str, Any] = {}
        if turbo_full_constant is not None:
            params["turbo_full_constant"] = bool(turbo_full_constant)
        if smu_unlock_tdp is not None:
            params["smu_unlock_tdp"] = bool(smu_unlock_tdp)
        return _hrpc_call("tuning.set_turbo_options", params)

    async def set_cpu_boost(self, enabled: bool) -> Dict[str, Any]:
        return _hrpc_call("tuning.set_cpu_boost", {"enabled": bool(enabled)})

    async def set_custom_fans(self, enabled: bool) -> Dict[str, Any]:
        return _hrpc_call("tuning.set_custom_fans", {"enabled": bool(enabled)})

    async def set_charge_limit(
        self,
        pct: int,
        full_once: Optional[bool] = None,
    ) -> Dict[str, Any]:
        params: Dict[str, Any] = {"percent": int(pct)}
        if full_once is not None:
            params["full_once"] = bool(full_once)
        return _hrpc_call("tuning.set_charge_limit", params)

    async def set_rgb(
        self,
        mode: Optional[str] = None,
        brightness: Optional[int] = None,
        color: Optional[List[int]] = None,
    ) -> Dict[str, Any]:
        params: Dict[str, Any] = {}
        if mode is not None:
            params["mode"] = mode
        if brightness is not None:
            params["brightness"] = int(brightness)
        if color is not None:
            params["color"] = [int(c) for c in color[:3]]
        return _hrpc_call("surfaces.set_rgb", params)

    async def set_cpu_scheduler(self, scheduler: str) -> Dict[str, Any]:
        return _hrpc_call("tuning.set_cpu_scheduler", {"scheduler": scheduler})

    async def set_gpu_clock(self, manual: bool, mhz: int = 1800) -> Dict[str, Any]:
        return _hrpc_call("tuning.set_gpu_clock", {"manual": bool(manual), "mhz": int(mhz)})

    async def disconnect_bt(self, mac: str) -> Dict[str, Any]:
        return _hrpc_call("peripherals.disconnect_bt", {"mac": mac})

    async def switch_to_desktop(self) -> Dict[str, Any]:
        return _hrpc_call("av.switch_to_desktop")

    async def get_bazzite_status(self) -> Dict[str, Any]:
        return _hrpc_call("ops.bazzite_status")

    async def suspend(self) -> Dict[str, Any]:
        return _hrpc_call("ops.suspend")

    async def hot_swap_slot(self) -> Dict[str, Any]:
        return _hrpc_post(HRPC_EDGE_SWAP_URL, {}, timeout=15.0)
