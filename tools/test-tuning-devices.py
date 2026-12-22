"""Exercise the actual Blender script with fake devices, without loading any drivers."""
import ctypes
import runpy
import sys
import unittest
from pathlib import Path
from types import SimpleNamespace as NS
from unittest.mock import Mock, patch


class RenderStarted(Exception):
    pass


class DeviceChecks(unittest.TestCase):
    def render(self, mode, count, cuda=1, init=0, query=0):
        def devices(out):
            ctypes.cast(out, ctypes.POINTER(ctypes.c_uint))[0] = count
            return query

        nvml = Mock()
        nvml.nvmlInit_v2.return_value = init
        nvml.nvmlDeviceGetCount_v2.side_effect = devices
        gpu = [NS(type="CUDA") for _ in range(cuda)]
        prefs = NS(get_devices_for_type=lambda _: gpu + [NS(type="CPU")])
        scene = NS(render=NS(), cycles=NS())
        context = NS(scene=scene, preferences=NS(addons={"cycles": NS(preferences=prefs)}))
        bpy = NS(context=context, ops=NS(render=NS(render=Mock(side_effect=RenderStarted))))
        script = Path(__file__).resolve().parents[1] / "crates/fanctl/src/app/configurations/tuning/blender.py"
        with (patch.dict(sys.modules, bpy=bpy), patch.object(sys, "argv", ["bench.py", mode, "270"]),
              patch.object(ctypes, "WinDLL", return_value=nvml) as load):
            try:
                runpy.run_path(str(script))
            finally:
                if mode == "CPU":
                    load.assert_not_called()
                else:
                    load.assert_called_once_with("nvml.dll", winmode=0x800)
                    self.assertEqual(nvml.nvmlShutdown.call_count, int(init == 0))

    def test_ambiguous_or_missing_card_never_renders(self):
        for mode in ("GPU", "MIXED"):
            for args in [(2,), (0,), (1, 2), (1, 0), (1, 1, 1), (1, 1, 0, 1)]:
                with self.subTest(mode=mode, args=args), self.assertRaises(RuntimeError):
                    self.render(mode, *args)

    def test_single_card_and_cpu_only_reach_render(self):
        for mode in ("GPU", "MIXED", "CPU"):
            with self.subTest(mode=mode), self.assertRaises(RenderStarted):
                self.render(mode, int(mode != "CPU"))


if __name__ == "__main__":
    unittest.main()
