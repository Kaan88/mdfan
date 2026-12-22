# Fixed factory scene. No file loading, preferences writes, output images or third-party scripts.
import bpy
import ctypes
import pathlib
import sys
import time

# Engine telemetry is NVML device 0. One Cycles-compatible card alone does
# not rule out another NVIDIA card that Cycles cannot use. Refuse ambiguity.
# Only query the system library inside this disposable Blender process.
def require_single_gpu(nvml):
    if nvml.nvmlInit_v2() != 0:
        raise RuntimeError("NVML unavailable")
    try:
        count = ctypes.c_uint()
        if nvml.nvmlDeviceGetCount_v2(ctypes.byref(count)) != 0 or count.value != 1:
            raise RuntimeError("Need exactly one NVIDIA device for telemetry")
    finally:
        nvml.nvmlShutdown()

mode, limit = sys.argv[-2:]
scene = bpy.context.scene
scene.render.engine = "CYCLES"
scene.render.resolution_percentage = 100
scene.render.resolution_x = 960
scene.render.resolution_y = 540
scene.cycles.samples = 32
scene.cycles.use_adaptive_sampling = False
scene.cycles.use_denoising = False
scene.cycles.device = "CPU"
if mode != "CPU":
    require_single_gpu(ctypes.WinDLL("nvml.dll", winmode=0x00000800))  # LOAD_LIBRARY_SEARCH_SYSTEM32
    prefs = bpy.context.preferences.addons["cycles"].preferences
    prefs.compute_device_type = "CUDA"
    devices = prefs.get_devices_for_type("CUDA")
    if sum(d.type == "CUDA" for d in devices) != 1:
        raise RuntimeError("A single CUDA device is required")
    for device in devices:
        device.use = device.type == "CUDA" or (mode == "MIXED" and device.type == "CPU")
    if mode == "MIXED" and not any(d.type == "CPU" and d.use for d in devices):
        raise RuntimeError("No CPU device for combined render")
    scene.cycles.device = "GPU"

deadline = time.monotonic() + int(limit)
while time.monotonic() < deadline:
    if "FINISHED" not in bpy.ops.render.render(write_still=False):
        raise RuntimeError("Render failed")
    with pathlib.Path("frames").open("ab") as progress:
        progress.write(b".")
