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

# The factory cube at 540p keeps a fast card idle between frames. Cover the view with a
# computed texture. Not with persistent data: Cycles then ignores a changed sample count.
def gpu_scene():
    scene.render.resolution_x = 1920
    scene.render.resolution_y = 1080
    scene.render.use_persistent_data = False
    material = bpy.data.materials.new("Load")
    material.use_nodes = True
    nodes, links = material.node_tree.nodes, material.node_tree.links
    shader = nodes["Principled BSDF"]
    noise = nodes.new("ShaderNodeTexNoise")
    noise.inputs["Scale"].default_value = 8
    noise.inputs["Detail"].default_value = 15
    bump = nodes.new("ShaderNodeBump")
    links.new(noise.outputs[0], shader.inputs["Roughness"])
    links.new(noise.outputs[1], shader.inputs["Base Color"])
    links.new(noise.outputs[0], bump.inputs["Height"])
    links.new(bump.outputs[0], shader.inputs["Normal"])
    cube = bpy.data.objects["Cube"].data.materials
    cube.clear()
    cube.append(material)
    bpy.ops.mesh.primitive_plane_add(size=40, location=(0, 0, -1))
    bpy.context.object.data.materials.append(material)

# One unit of work is always the same number of samples, so runs compare. Only how many go into
# one frame follows the card's speed: long enough to keep it busy, short enough to report.
# Cycles shares each frame between the CPU and the card anew, so short combined frames leave the
# card waiting.
BLOCK, MOST = 16, 1024
TARGET = 15.0 if mode == "MIXED" else 3.0

def next_blocks(blocks, seconds):
    return max(1, min(MOST, blocks * 4, round(blocks * TARGET / max(seconds, 0.001))))

blocks = 1
if mode != "CPU":
    gpu_scene()
deadline = time.monotonic() + int(limit)
while time.monotonic() < deadline:
    if mode != "CPU":
        scene.cycles.samples = blocks * BLOCK
    started = time.monotonic()
    if "FINISHED" not in bpy.ops.render.render(write_still=False):
        raise RuntimeError("Render failed")
    with pathlib.Path("frames").open("ab") as progress:
        progress.write(b"." * blocks)
    if mode != "CPU":
        blocks = next_blocks(blocks, time.monotonic() - started)
