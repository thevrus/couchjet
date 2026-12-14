# Renders the keys of the upright iPad's handheld panel (TouchPad.swift, `Handheld`) as
# transparent PNGs into Sources/Resources/Handheld.xcassets: glossy black keys on a glossy
# black body, each in its well with its shadows, from one light at the top left.
#
#   blender -b -P apps/apple/scripts/render-handheld.py
#
# One Blender unit is one millimetre of the handheld, sized from a portable console's own
# controls (measured off a straight-on photo, the 95 mm screen as the ruler). Each image is
# the key's frame grown by MARGIN on every side, centred on the frame, so the app lays it
# over the frame. Keys that share a frame (the D-pad's arrows) are rendered in place in it.

import bpy, bmesh, json, math, os
from mathutils import Vector, Euler

HERE = os.path.dirname(os.path.abspath(__file__))
OUT = os.path.normpath(os.path.join(HERE, "..", "Sources", "Resources", "Handheld.xcassets"))
PX = 24          # pixels a millimetre: about 1.5 times the largest iPad's
MARGIN = 2.0     # millimetres around each frame, for shadows and rims
SAMPLES = 128

# The sizes the app lays out (TouchLayout.init(panel:)); keep the two in step.
FACE = 7.8          # face button
FACE_REACH = 9.4    # face button centre from the cluster's centre
DISH = 25.0         # the D-pad's round dish
NUB = 10.5          # stick cap
NUB_WELL = 14.0     # its recess
PILL = (9.0, 4.0)   # Create, Options
ROUND = 6.5         # PS
SHOULDER = (16.0, 6.5)
TOUCHPAD = (26.0, 8.0)


def lin(r, g, b):
    f = lambda c: c / 12.92 if c <= 0.04045 else ((c + 0.055) / 1.055) ** 2.4
    return (f(r), f(g), f(b), 1)


BODY = lin(0.045, 0.045, 0.05)
# Inside the D-pad's dish and the stick's recess: the shell's own piano black (render-shell.py).
INSIDE = lin(0.022, 0.022, 0.025)
KEY = lin(0.1, 0.1, 0.11)
RUBBER = lin(0.13, 0.13, 0.14)


# MARK: Scene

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
    scene.render.film_transparent = True
    scene.view_settings.view_transform = "Standard"
    scene.render.image_settings.file_format = "PNG"
    scene.render.image_settings.color_mode = "RGBA"

    world = bpy.data.worlds.new("world")
    scene.world = world
    world.use_nodes = True
    bg = world.node_tree.nodes["Background"]
    bg.inputs[0].default_value = (0.5, 0.5, 0.52, 1)
    bg.inputs[1].default_value = 0.35

    to_light = Vector((-0.42, 0.5, 0.86)).normalized()
    sun_data = bpy.data.lights.new("sun", "SUN")
    sun_data.energy = 2.4
    sun_data.angle = math.radians(12)
    sun = bpy.data.objects.new("sun", sun_data)
    scene.collection.objects.link(sun)
    sun.rotation_euler = to_light.to_track_quat("Z", "Y").to_euler()

    # Soft boxes for black gloss to show its shape in: a big one with the sun, a strip low right.
    def box(name, direction, distance, w, h, energy):
        data = bpy.data.lights.new(name, "AREA")
        data.shape = "RECTANGLE"
        data.size, data.size_y = w, h
        data.energy = energy
        obj = bpy.data.objects.new(name, data)
        scene.collection.objects.link(obj)
        d = Vector(direction).normalized()
        obj.location = d * distance
        obj.rotation_euler = d.to_track_quat("Z", "Y").to_euler()

    box("key", (-0.42, 0.5, 0.86), 160, 120, 80, 9e4)
    box("rim", (0.7, -0.45, 0.55), 160, 160, 20, 2.5e4)

    cam_data = bpy.data.cameras.new("cam")
    cam_data.type = "ORTHO"
    cam = bpy.data.objects.new("cam", cam_data)
    scene.collection.objects.link(cam)
    scene.camera = cam
    # Tipped a little toward the bottom of the screen, so the near walls of the keys show.
    tilt = math.radians(8)
    cam.location = (0, -300 * math.sin(tilt), 300 * math.cos(tilt))
    cam.rotation_euler = (tilt, 0, 0)
    cam_data.clip_end = 1000
    return scene, cam


def material(name, color, roughness, coat=0.0, bump=0.0):
    m = bpy.data.materials.new(name)
    m.use_nodes = True
    nodes, links = m.node_tree.nodes, m.node_tree.links
    p = nodes["Principled BSDF"]
    p.inputs["Base Color"].default_value = color
    p.inputs["Roughness"].default_value = roughness
    if coat:
        p.inputs["Coat Weight"].default_value = coat
        p.inputs["Coat Roughness"].default_value = 0.05
    if bump:
        # A fine knurl, for a thumb to grip.
        tex = nodes.new("ShaderNodeTexVoronoi")
        tex.inputs["Scale"].default_value = bump
        b = nodes.new("ShaderNodeBump")
        b.inputs["Strength"].default_value = 0.35
        b.inputs["Distance"].default_value = 0.08
        links.new(tex.outputs["Distance"], b.inputs["Height"])
        links.new(b.outputs["Normal"], p.inputs["Normal"])
    return m


def link(obj):
    bpy.context.scene.collection.objects.link(obj)
    return obj


# MARK: Outlines

def rounded(corners):
    """corners: [(x, y, r)] counter-clockwise, convex where rounded."""
    pts = []
    n = len(corners)
    for i, (x, y, r) in enumerate(corners):
        p = Vector((x, y))
        if r <= 0:
            pts.append(p)
            continue
        a = Vector(corners[i - 1][:2]) - p
        b = Vector(corners[(i + 1) % n][:2]) - p
        ua, ub = a.normalized(), b.normalized()
        # The arc's centre sits on the corner's bisector, `r` from both edges.
        half = ua.angle(ub) / 2
        centre = p + (ua + ub).normalized() * (r / math.sin(half))
        t1 = p + ua * (r / math.tan(half))
        t2 = p + ub * (r / math.tan(half))
        a0 = math.atan2((t1 - centre).y, (t1 - centre).x)
        a1 = math.atan2((t2 - centre).y, (t2 - centre).x)
        d = (a1 - a0 + math.pi) % (2 * math.pi) - math.pi
        steps = 14
        for s in range(steps + 1):
            t = a0 + d * s / steps
            pts.append(centre + Vector((math.cos(t), math.sin(t))) * r)
    out = []
    for q in pts:
        # Arcs that meet end to end share a point: no sliver edges, which the dome's inset
        # would blow up.
        if not out or (q - out[-1]).length > 1e-3:
            out.append(q)
    if (out[0] - out[-1]).length < 1e-3:
        out.pop()
    return out


def rect(w, h, r):
    x, y = w / 2, h / 2
    r = min(r, x, y)
    return rounded([(x, y, r), (-x, y, r), (-x, -y, r), (x, -y, r)])


def circle(d, grow=0):
    return rect(d + 2 * grow, d + 2 * grow, d / 2 + grow)


def stadium(w, h, grow=0):
    return rect(w + 2 * grow, h + 2 * grow, h / 2 + grow)


def arrow(grow=0):
    """One D-pad key pointing up, its point toward the dish's centre: 6.7 mm wide, 7.5 long."""
    w, g = 6.7 / 2 + grow, grow
    return rounded([(w, 10.4 + g, 1.1 + g), (-w, 10.4 + g, 1.1 + g), (-w, 5.6, 0.9 + g),
                    (0, 3.0 - g, 0.9 + g), (w, 5.6, 0.9 + g)])


def moved(pts, dx, dy, degrees=0):
    c, s = math.cos(math.radians(degrees)), math.sin(math.radians(degrees))
    return [Vector((p.x * c - p.y * s + dx, p.x * s + p.y * c + dy)) for p in pts]


# MARK: Solids

def prism(name, pts, z0, z1, mat=None, dome=0.0, span=0.0, smooth=True):
    """`dome` raises the top into a cap that rises `dome` over `span` in from the edge."""
    me = bpy.data.meshes.new(name)
    bm = bmesh.new()
    bottom = [bm.verts.new((p.x, p.y, z0)) for p in pts]
    top = [bm.verts.new((p.x, p.y, z1)) for p in pts]
    bm.faces.new(list(reversed(bottom)))
    cap = bm.faces.new(top)
    n = len(pts)
    for i in range(n):
        j = (i + 1) % n
        bm.faces.new((bottom[i], bottom[j], top[j], top[i]))
    bm.normal_update()
    if dome:
        steps = 12
        height = lambda x: dome * (1 - (1 - x) ** 2)
        for i in range(1, steps + 1):
            x0, x1 = (i - 1) / steps, i / steps
            bmesh.ops.inset_region(bm, faces=[cap], thickness=span / steps,
                                   depth=height(x1) - height(x0), use_even_offset=True)
    bm.to_mesh(me)
    bm.free()
    obj = link(bpy.data.objects.new(name, me))
    if mat:
        obj.data.materials.append(mat)
    # Flat for the body's slabs: a boolean leaves long thin faces that smooth shading bends.
    for f in obj.data.polygons:
        f.use_smooth = smooth
    return obj


def bevel(obj, width, segments=6, profile=0.5):
    m = obj.modifiers.new("bevel", "BEVEL")
    m.width = width
    m.segments = segments
    m.profile = profile
    m.limit_method = "ANGLE"
    m.angle_limit = math.radians(50)
    obj.modifiers.new("smooth", "WEIGHTED_NORMAL")
    return obj


def well(hole, depth, canvas, inside, bowl=None):
    """The body around a hole: a shadow catcher on top, `inside` for its walls and floor.
    `bowl` (a radius) sinks a round bowl instead of straight walls."""
    w, h = canvas
    top = prism("body", rect(w * 3, h * 3, 0), -0.3, 0, smooth=False)
    cut = prism("cut", hole, -5, 5)
    b = top.modifiers.new("hole", "BOOLEAN")
    b.operation, b.object, b.solver = "DIFFERENCE", cut, "EXACT"
    cut.hide_render = True
    top.is_shadow_catcher = True
    cup = prism("cup", rect(w * 3, h * 3, 0), -depth - 2, -0.31, inside, smooth=False)
    if bowl:
        # The bowl's faces come from a sphere: smooth them, sharp only at its rim.
        cup.data.polygons.foreach_set("use_smooth", [True] * len(cup.data.polygons))
        cup.modifiers.new("smooth", "WEIGHTED_NORMAL").keep_sharp = True
    if bowl:
        sink = bpy.data.objects.new("sink", bpy.data.meshes.new("sink"))
        bm = bmesh.new()
        big = (bowl ** 2 + depth ** 2) / (2 * depth)
        bmesh.ops.create_uvsphere(bm, u_segments=256, v_segments=256, radius=big)
        bm.to_mesh(sink.data)
        bm.free()
        sink.data.polygons.foreach_set("use_smooth", [True] * len(sink.data.polygons))
        link(sink)
        sink.location.z = big - depth
    else:
        sink = prism("sink", hole, -depth, 5)
    b = cup.modifiers.new("sink", "BOOLEAN")
    b.operation, b.object, b.solver = "DIFFERENCE", sink, "EXACT"
    sink.hide_render = True


def catcher(z, canvas):
    w, h = canvas
    plane = prism("floor", rect(w * 3, h * 3, 0), z - 0.3, z, smooth=False)
    plane.is_shadow_catcher = True


# MARK: Rendering

def clean(path):
    """The shadow catcher leaves a faint floor of alpha over the whole image: lift it out."""
    import numpy as np
    img = bpy.data.images.load(path)
    px = np.array(img.pixels[:]).reshape(-1, 4)
    floor = 0.04
    px[:, 3] = np.clip((px[:, 3] - floor) / (1 - floor), 0, 1)
    img.pixels[:] = px.ravel()
    img.save()


def render(name, frame, cam):
    """`frame`: the key's frame in millimetres; the image adds MARGIN all round."""
    scene = bpy.context.scene
    w, h = frame[0] + 2 * MARGIN, frame[1] + 2 * MARGIN
    scene.render.resolution_x = int(round(w * PX))
    scene.render.resolution_y = int(round(h * PX))
    cam.data.ortho_scale = max(w, h)
    folder = os.path.join(OUT, name + ".imageset")
    os.makedirs(folder, exist_ok=True)
    scene.render.filepath = os.path.join(folder, name + ".png")
    bpy.ops.render.render(write_still=True)
    clean(scene.render.filepath)
    with open(os.path.join(folder, "Contents.json"), "w") as f:
        json.dump({"images": [{"idiom": "universal", "filename": name + ".png"}],
                   "info": {"author": "xcode", "version": 1}}, f, indent=2)
    print("rendered", name)


def key(name, outline, frame, mat, height, depth=1.2, gap=0.3, drop=0.7, dome=0.5, rounding=0.6,
        span=None):
    """A key in its well, up and pushed in. `outline(grow)` is placed in the frame already;
    `mat` makes the key's material (each render starts a fresh scene)."""
    if ONLY and not name.startswith(ONLY):
        return
    for state, down in (("up", 0), ("down", drop)):
        scene, cam = reset()
        inside = material("inside", BODY, 0.45)
        well(outline(gap), depth, frame, inside)
        k = prism("key", outline(0), -depth + 0.2, height, mat(), dome=dome,
                  span=span or min(frame) * 0.3)
        bevel(k, rounding, 8)
        k.location.z = -down
        render(f"hh-{name}-{state}", frame, cam)


ONLY = os.environ.get("ONLY")


def main():
    gloss = lambda: material("key", KEY, 0.16, 1.0)

    key("face", lambda g: circle(FACE, g), (FACE, FACE), gloss, height=1.4, dome=0.7)
    key("round", lambda g: circle(ROUND, g), (ROUND, ROUND), gloss, height=1.0, dome=0.4)
    key("shoulder", lambda g: stadium(*SHOULDER, g), SHOULDER, gloss, height=1.4, dome=0.5)
    key("pill", lambda g: stadium(*PILL, g), PILL, gloss, height=0.9, dome=0.3, rounding=0.5)

    # The D-pad: a round dish, and each arrow rendered in place in it so they share its frame.
    dish = (DISH, DISH)
    scene, cam = reset()
    well(circle(DISH), 1.0, dish, material("inside", INSIDE, 0.3), bowl=DISH / 2)
    render("hh-dish", dish, cam)
    for name, turn in (("u", 0), ("l", 90), ("d", 180), ("r", 270)):
        key(f"arrow-{name}", lambda g, t=turn: moved(arrow(g), 0, 0, t), dish, gloss,
            height=1.2, dome=0, rounding=0.35, drop=0.6)

    # The thin ridge that rings the face buttons, through their centres.
    ring = 2 * FACE_REACH + FACE
    scene, cam = reset()
    catcher(0, (ring, ring))
    bpy.ops.mesh.primitive_torus_add(major_radius=FACE_REACH, minor_radius=0.28,
                                     major_segments=192, minor_segments=16)
    torus = bpy.context.active_object
    torus.data.materials.append(gloss())
    for f in torus.data.polygons:
        f.use_smooth = True
    render("hh-ring", (ring, ring), cam)

    # The touchpad: a glossy panel sunk a little into the body.
    scene, cam = reset()
    well(rect(*TOUCHPAD, 2.0), 0.6, TOUCHPAD, material("pad", KEY, 0.35, 0.4))
    render("hh-touchpad", TOUCHPAD, cam)

    # A stick: its recess, and its cap, rendered over the recess floor so the cap's shadow
    # travels with it. A flat rubber disc, a little dished, with a fine knurl.
    scene, cam = reset()
    well(circle(NUB_WELL), 1.6, (NUB_WELL, NUB_WELL), material("inside", INSIDE, 0.35), bowl=NUB_WELL / 2)
    render("hh-socket", (NUB_WELL, NUB_WELL), cam)
    for state, down in (("up", 0), ("down", 0.6)):
        scene, cam = reset()
        catcher(-1.6, (NUB, NUB))
        cap = prism("cap", circle(NUB), -1.6, 0.9, material("rubber", RUBBER, 0.75, bump=90))
        bevel(cap, 1.0, 8)
        cap.location.z = -down
        render(f"hh-cap-{state}", (NUB, NUB), cam)

    with open(os.path.join(OUT, "Contents.json"), "w") as f:
        json.dump({"info": {"author": "xcode", "version": 1}}, f, indent=2)


main()
