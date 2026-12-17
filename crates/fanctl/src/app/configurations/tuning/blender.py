# Fixed factory scene. No file loading, preferences writes, output images or third-party scripts.
import bpy
import pathlib
import sys
import time

mode = sys.argv[-1]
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

deadline = time.monotonic() + 300
while time.monotonic() < deadline:
    if "FINISHED" not in bpy.ops.render.render(write_still=False):
        raise RuntimeError("Render failed")
    with pathlib.Path("frames").open("ab") as progress:
        progress.write(b".")
