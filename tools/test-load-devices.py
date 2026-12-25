"""Exercise the actual Blender script with fake devices, without loading any drivers."""
import contextlib
import ctypes
import runpy
import sys
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace as NS
from unittest.mock import MagicMock, Mock, patch


class RenderStarted(Exception):
    pass


class DeviceChecks(unittest.TestCase):
    def render(self, mode, count, cuda=1, init=0, query=0, frame=None):
        def devices(out):
            ctypes.cast(out, ctypes.POINTER(ctypes.c_uint))[0] = count
            return query

        nvml = Mock()
        nvml.nvmlInit_v2.return_value = init
        nvml.nvmlDeviceGetCount_v2.side_effect = devices
        gpu = [NS(type="CUDA") for _ in range(cuda)]
        prefs = NS(get_devices_for_type=lambda _: gpu + [NS(type="CPU")])
        scene = NS(render=NS(), cycles=NS())
        context = NS(scene=scene, preferences=NS(addons={"cycles": NS(preferences=prefs)}), object=MagicMock())
        frame = frame or Mock(side_effect=RenderStarted)
        bpy = NS(context=context, data=MagicMock(), ops=NS(render=NS(render=frame), mesh=Mock()))
        self.scene = scene
        script = Path(__file__).resolve().parents[1] / "crates/fanctl/src/app/configurations/tune_fans/blender.py"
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

    def frames(self, mode, samples_per_second, count):
        """The samples of each frame on a card this fast, and the progress written for them."""
        clock, taken = [0.0], []

        def frame(write_still):
            if len(taken) == count:
                raise RenderStarted
            taken.append(self.scene.cycles.samples)
            clock[0] += taken[-1] / samples_per_second
            return {"FINISHED"}

        # The scene is only known once render() has made it.
        with tempfile.TemporaryDirectory() as folder, contextlib.chdir(folder), \
                patch("time.monotonic", lambda: clock[0]):
            with self.assertRaises(RenderStarted):
                self.render(mode, int(mode != "CPU"), frame=frame)
            return taken, Path("frames").stat().st_size

    def test_gpu_frames_fit_the_card_and_count_equal_work(self):
        for mode, low, high in (("GPU", 2, 4), ("MIXED", 10, 20)):
            for speed in (4, 16, 70, 1000):
                with self.subTest(mode=mode, speed=speed):
                    taken, written = self.frames(mode, speed, 8)
                    self.assertEqual(taken[0], 16)
                    self.assertIs(self.scene.render.use_persistent_data, False)
                    self.assertEqual(written * 16, sum(taken))
                    self.assertTrue(taken[-1] == 16 or low <= taken[-1] / speed <= high, taken)
        self.assertLessEqual(max(self.frames("GPU", 1e9, 12)[0]), 1024 * 16)

    def test_cpu_frames_never_change(self):
        self.assertEqual(self.frames("CPU", 100, 5), ([32] * 5, 5))


if __name__ == "__main__":
    unittest.main()
