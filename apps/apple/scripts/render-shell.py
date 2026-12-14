# Renders the shell of the upright iPad's handheld panel (TouchPad.swift, `HandheldBody`):
# piano-black plastic with sides that curve away and the recessed window the picture sits in,
# as one JPEG into Sources/Resources/Handheld.xcassets.
#
#   blender -b -P apps/apple/scripts/render-shell.py        (PREVIEW=0.25 for a quick look)
#
# One Blender unit is a thousandth of the screen's width. `HandheldFrame` places the window by
# width alone, so the app draws this image at the screen's width from the top, on any iPad, and
# the window lands where the picture is. The image is tall enough for a narrow upright window.

import bpy, json, math, os
from mathutils import Vector

HERE = os.path.dirname(os.path.abspath(__file__))
OUT = os.path.normpath(os.path.join(HERE, "..", "Sources", "Resources", "Handheld.xcassets", "hh-body.imageset"))
SCALE = float(os.environ.get("PREVIEW", "1"))
WIDTH_PX = round(2064 * SCALE)   # the largest iPad's width in pixels
TALL = 2.1                        # height over width
SAMPLES = 96 if SCALE == 1 else 24

# HandheldFrame(screen:), in thousandths of the width; keep the two in step.
MARGIN, PAD = 24, 22
PICTURE_H = (1000 - 2 * (MARGIN + PAD)) * 9 / 16
WINDOW = (MARGIN, MARGIN, 1000 - 2 * MARGIN, PAD + PICTURE_H + PAD * 1.7)   # x, y down, w, h
H = 1000 * TALL


def lin(v):
    return v / 12.92 if v <= 0.04045 else ((v + 0.055) / 1.055) ** 2.4


def reset():
    bpy.ops.wm.read_factory_settings(use_empty=True)
    scene = bpy.context.scene
    scene.render.engine = "CYCLES"
    prefs = bpy.context.preferences.addons["cycles"].preferences
    try:
        prefs.compute_device_type = "METAL"
        prefs.get_devices()
        for d in prefs.devices:
            d.use = True
        scene.cycles.device = "GPU"
    except Exception:
        pass
    scene.cycles.samples = SAMPLES
    scene.cycles.use_denoising = True
    scene.view_settings.view_transform = "Standard"
    scene.render.resolution_x = WIDTH_PX
    scene.render.resolution_y = round(WIDTH_PX * TALL)
    scene.render.image_settings.file_format = "JPEG"
    scene.render.image_settings.quality = 88
    world = bpy.data.worlds.new("world")
    scene.world = world
    world.use_nodes = True
    bg = world.node_tree.nodes["Background"]
    bg.inputs[0].default_value = (0.006, 0.006, 0.007, 1)
    return scene


def link(obj):
    bpy.context.scene.collection.objects.link(obj)
    return obj


def piano():
    m = bpy.data.materials.new("piano")
    m.use_nodes = True
    nodes, links = m.node_tree.nodes, m.node_tree.links
    p = nodes["Principled BSDF"]
    p.inputs["Base Color"].default_value = (lin(0.03), lin(0.03), lin(0.034), 1)
    p.inputs["Roughness"].default_value = 0.35
    p.inputs["Coat Weight"].default_value = 1.0
    p.inputs["Coat Roughness"].default_value = 0.06
    # Molded plastic is never a perfect mirror: a faint orange peel in the clear coat.
    tex = nodes.new("ShaderNodeTexNoise")
    tex.inputs["Scale"].default_value = 0.9
    tex.inputs["Detail"].default_value = 6
    coord = nodes.new("ShaderNodeTexCoord")
    links.new(coord.outputs["Object"], tex.inputs["Vector"])
    b = nodes.new("ShaderNodeBump")
    b.inputs["Strength"].default_value = 0.04
    links.new(tex.outputs["Fac"], b.inputs["Height"])
    links.new(b.outputs["Normal"], p.inputs["Coat Normal"])
    return m


def screen_black():
    m = bpy.data.materials.new("screen")
    m.use_nodes = True
    p = m.node_tree.nodes["Principled BSDF"]
    p.inputs["Base Color"].default_value = (0.002, 0.002, 0.0025, 1)
    p.inputs["Roughness"].default_value = 0.5
    p.inputs["Specular IOR Level"].default_value = 0.15
    return m


def softbox(name, centre, size, rotation_z, strength, height):
    """A light panel above the shell that the gloss mirrors: brightest along its middle,
    falling off to nothing at its long edges. Never seen straight by the camera."""
    bpy.ops.mesh.primitive_plane_add(size=1, location=(centre[0], centre[1], height))
    obj = bpy.context.object
    obj.name = name
    obj.scale = (size[0], size[1], 1)
    obj.rotation_euler = (math.pi, 0, math.radians(rotation_z))   # facing down
    m = bpy.data.materials.new(name)
    m.use_nodes = True
    nodes, links = m.node_tree.nodes, m.node_tree.links
    nodes.remove(nodes["Principled BSDF"])
    em = nodes.new("ShaderNodeEmission")
    em.inputs["Strength"].default_value = strength
    coord = nodes.new("ShaderNodeTexCoord")
    sep = nodes.new("ShaderNodeSeparateXYZ")
    links.new(coord.outputs["Generated"], sep.inputs[0])
    # 0 at the long edges, 1 along the middle, smooth.
    ramp = nodes.new("ShaderNodeValToRGB")
    ramp.color_ramp.interpolation = "EASE"
    ramp.color_ramp.elements[0].position = 0.0
    ramp.color_ramp.elements[0].color = (0, 0, 0, 1)
    ramp.color_ramp.elements[1].position = 0.5
    ramp.color_ramp.elements[1].color = (1, 1, 1, 1)
    e = ramp.color_ramp.elements.new(1.0)
    e.color = (0, 0, 0, 1)
    links.new(sep.outputs["Y"], ramp.inputs["Fac"])
    links.new(ramp.outputs["Color"], em.inputs["Color"])
    links.new(em.outputs[0], nodes["Material Output"].inputs["Surface"])
    obj.data.materials.append(m)
    obj.visible_camera = False
    obj.visible_shadow = False
    return obj


def shell(mat):
    """The face as a height field over a fine grid: flat, falling away in a quarter round along
    the sides and top (where the iPad's edge is), and stepping down into the window with a
    moulded edge."""
    import numpy as np
    step = 0.75 if SCALE == 1 else 2.0
    xs = np.arange(0, 1000 + step / 2, step)
    ys = np.arange(0, H + 40, step)          # down the screen
    X, Y = np.meshgrid(xs, ys)

    # The outer edge: a quarter round of radius R.
    R = 22.0
    d = np.minimum(np.minimum(X, 1000 - X), Y)
    edge = np.where(d < R, -R + np.sqrt(np.maximum(R * R - (R - d) ** 2, 0)), 0.0)

    # The window: signed distance to its rounded outline, negative inside.
    x, y, w, h = WINDOW
    r = 15.0
    qx = np.abs(X - (x + w / 2)) - (w / 2 - r)
    qy = np.abs(Y - (y + h / 2)) - (h / 2 - r)
    sdf = np.hypot(np.maximum(qx, 0), np.maximum(qy, 0)) + np.minimum(np.maximum(qx, qy), 0) - r
    t = np.clip((sdf + 4.5) / 4.5, 0, 1)      # 0 on the floor, 1 at the rim
    window = -5.0 * (1 - t * t * (3 - 2 * t))
    Z = np.minimum(edge, window)

    ny, nx = Z.shape
    co = np.stack([X, -Y, Z], axis=-1).reshape(-1, 3).astype(np.float32)
    idx = np.arange(nx * ny).reshape(ny, nx)
    a, b = idx[:-1, :-1].ravel(), idx[:-1, 1:].ravel()
    c, e = idx[1:, 1:].ravel(), idx[1:, :-1].ravel()
    # Counter-clockwise seen from above (y runs down the screen, so -Y flips it).
    loops = np.stack([a, e, c, b], axis=-1).ravel().astype(np.int32)
    nf = len(a)

    me = bpy.data.meshes.new("shell")
    me.vertices.add(len(co))
    me.vertices.foreach_set("co", co.ravel())
    me.loops.add(len(loops))
    me.loops.foreach_set("vertex_index", loops)
    me.polygons.add(nf)
    me.polygons.foreach_set("loop_start", np.arange(0, 4 * nf, 4, dtype=np.int32))
    me.polygons.foreach_set("loop_total", np.full(nf, 4, dtype=np.int32))
    # Under the window, the dark of a switched-off screen behind clear plastic.
    zf = Z[:-1, :-1].ravel()
    me.polygons.foreach_set("material_index", (zf < -4.9).astype(np.int32))
    me.polygons.foreach_set("use_smooth", np.ones(nf, dtype=bool))
    me.update(calc_edges=True)
    me.validate()
    obj = link(bpy.data.objects.new("shell", me))
    obj.data.materials.append(mat)
    obj.data.materials.append(screen_black())
    return obj


def main():
    scene = reset()
    shell(piano())

    # The room the gloss mirrors: a broad soft band across the upper left, a fainter one low on
    # the right, and tall strips at both sides for the curved edges.
    softbox("upper", (-100, 400), (9000, 520), -38, 1.3, 2600)
    softbox("lower", (1500, -3600), (9000, 420), -38, 0.45, 2600)
    for name, xpos, strength in (("left", -700, 6.0), ("right", 1700, 2.0)):
        bpy.ops.mesh.primitive_plane_add(size=1, location=(xpos, -H / 2, 250))
        side = bpy.context.object
        side.name = name
        side.scale = (200, H * 1.4, 1)
        side.rotation_euler = (0, math.radians(90 if xpos < 0 else -90), 0)
        m = bpy.data.materials.new(name)
        m.use_nodes = True
        nodes = m.node_tree.nodes
        nodes.remove(nodes["Principled BSDF"])
        em = nodes.new("ShaderNodeEmission")
        em.inputs["Strength"].default_value = strength
        m.node_tree.links.new(em.outputs[0], nodes["Material Output"].inputs["Surface"])
        side.data.materials.append(m)
        side.visible_camera = False

    # A soft key from the upper left, the same direction the keys were lit from.
    data = bpy.data.lights.new("key", "AREA")
    data.size = 1500
    data.energy = 1.2e7
    key = link(bpy.data.objects.new("key", data))
    d = Vector((-0.42, 0.5, 0.86)).normalized()
    key.location = Vector((500, -H / 2, 0)) + d * 3000
    key.rotation_euler = d.to_track_quat("Z", "Y").to_euler()

    # Far above, a long lens: the face maps flat to the image, its gloss still varies across it.
    cam_data = bpy.data.cameras.new("cam")
    cam_data.sensor_fit = "HORIZONTAL"
    cam_data.angle = 2 * math.atan(500 / 3200)
    cam_data.clip_end = 10000
    cam = link(bpy.data.objects.new("cam", cam_data))
    cam.location = (500, -H / 2, 3200)
    scene.camera = cam

    os.makedirs(OUT, exist_ok=True)
    path = os.path.join(OUT, "hh-body.jpg") if SCALE == 1 else os.environ.get("PREVIEW_OUT", "/tmp/hh-body.jpg")
    scene.render.filepath = path
    bpy.ops.render.render(write_still=True)
    if SCALE == 1:
        with open(os.path.join(OUT, "Contents.json"), "w") as f:
            json.dump({"images": [{"idiom": "universal", "filename": "hh-body.jpg"}],
                       "info": {"author": "xcode", "version": 1}}, f, indent=2)
    print("wrote", path)


main()
