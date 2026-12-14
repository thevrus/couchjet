# Renders the app icon: a photographed blue fluted-lacquer tile with a raised white enamel C
# (the C traced from the Couchjet wordmark). One scene writes every platform's icon:
#
#   apps/apple/scripts/render-icon.sh       (Mac and iPhone/iPad release + grey Debug, Android)
#
# By hand: blender -b --python-exit-code 1 -P render-icon.py -- out.png RES SAMPLES [key=value ...]
#   frame=1.0     full-bleed opaque art for Icon Composer (the system cuts the shape)
#   frame=0.6667  full-bleed art for an Android adaptive background (72 of 108 dp shows)
#   no frame      the tile alone on a transparent canvas, for a legacy .icns
#   grey=path     also write a greyscale copy there (the Debug icon)
# Building blocks come from the maquette skill's iconlib.py (MAQUETTE_SKILL, default below).
import os, sys, math, re, bpy
sys.dont_write_bytecode = True
SKILL = os.environ.get("MAQUETTE_SKILL", os.path.expanduser("~/.claude/skills/maquette"))
sys.path.insert(0, os.path.join(SKILL, "scripts"))
from iconlib import *

OUT, RES, SAMPLES = args()
O = opts(flutes=20, raise_=0.24, fin="gloss", gsize=10, gr=0.3, gd=0.04, gm=0.25, frame=0.0, grey="")
setup()

TILT, THICK = VIEW["relief"]
body = plate(n=5.0, thickness=THICK)
# frame > 0: full-bleed, opaque art for a system mask (Icon Composer, Android adaptive icon). The tile is
# grown past the canvas and the 8.24-unit icon area spans `frame` of the canvas width.
FRAME = float(O["frame"]); S = 1.3 / FRAME if FRAME else 1.0
body.scale = (S, S, 1); bpy.context.view_layer.update()
# real flutes: shallow rounded grooves between slats, cut into the face
nf = round(int(O["flutes"]) * S); pitch = 8.24 / int(O["flutes"]); R, ZC = float(O["gr"]), TOP + float(O["gr"]) - float(O["gd"])
cs = []
for i in range(1, nf):
    x = -nf * pitch / 2 + i * pitch
    yh = 4.12 * (1 - abs(x / 4.12) ** 5) ** 0.2 - float(O["gm"])   # stay on the flat face, off the rolled edge
    yh = 4.12 * S + 2   # run off the edge: no flat band, no square ends
    if yh < 0.5: continue
    bpy.ops.mesh.primitive_cylinder_add(vertices=24, radius=R, depth=2 * yh, location=(x, 0, ZC),
                                        rotation=(math.radians(90), 0, 0))
    cs.append(bpy.context.active_object)
for c in cs:   # after the rim bevel: cutting before it makes the bevel spike at the corners
    bo = cut(body, c); body.modifiers.move(list(body.modifiers).index(bo), len(body.modifiers) - 1)

# fluted blue lacquer: vertical slats in the bump, a spotlit centre falling to navy at the edges
m = plastic("flute", (0.05, 0.22, 0.85, 1), finish=O["fin"])
N, L = m.node_tree.nodes, m.node_tree.links
b = N["Principled BSDF"]
tc = N.new("ShaderNodeTexCoord")
CO = N.new("ShaderNodeNewGeometry").outputs["Position"] if FRAME else tc.outputs["Object"]
wave = N.new("ShaderNodeTexWave"); wave.wave_type = "BANDS"; wave.bands_direction = "X"
wave.wave_profile = "SAW"; wave.inputs["Scale"].default_value = 2 * math.pi / 20 * float(O["flutes"]) / 8.24
wave.inputs["Distortion"].default_value = 0.0
L.new(CO, wave.inputs["Vector"])
bp = N.new("ShaderNodeBump"); bp.inputs["Strength"].default_value = 1.0; bp.inputs["Distance"].default_value = 0.06
old = [l for l in L if l.to_socket == b.inputs["Normal"]]
if old: L.new(old[0].from_socket, bp.inputs["Normal"]); L.remove(old[0])
L.new(wave.outputs["Fac"], bp.inputs["Height"]); L.new(bp.outputs["Normal"], b.inputs["Normal"])
# spotlight falloff: distance from a point a little above centre
vec = N.new("ShaderNodeVectorMath"); vec.operation = "DISTANCE"; vec.inputs[1].default_value = (0.3, 0.9, 0)
L.new(CO, vec.inputs[0])
fall = remap(N, L, vec.outputs["Value"], 1.3, 5.6, 0.0, 1.0); fall.interpolation_type = "SMOOTHSTEP"
mix = N.new("ShaderNodeMix"); mix.data_type = "RGBA"
mix.inputs["A"].default_value = (0.02, 0.17, 0.85, 1); mix.inputs["B"].default_value = (0.001, 0.004, 0.03, 1)
L.new(fall.outputs["Result"], mix.inputs["Factor"]); L.new(mix.outputs["Result"], b.inputs["Base Color"])
body.data.materials.append(m)

# the C, traced from C.svg (M/V/H/Q path), scaled 1.2 about the canvas centre like icon.json
D = ("M629.19 594.4V612.71Q629.19 687.18 603.86 717.09Q578.53 747 512.61 747Q446.69 747 420.75 717.09"
     "Q394.81 687.18 394.81 612.71V411.29Q394.81 336.82 420.75 306.91Q446.69 277 512.61 277Q578.53 277 603.86 306.91"
     "Q629.19 336.82 629.19 411.29V429.6Q629.19 443.03 624.62 447.6Q620.04 452.18 606.61 452.18H567.55"
     "Q554.12 452.18 549.54 447.6Q544.96 443.03 544.96 429.6V396.64Q544.96 362.45 513.22 362.45"
     "Q481.48 362.45 481.48 396.64V627.36Q481.48 661.55 513.22 661.55Q544.96 661.55 544.96 627.36V594.4"
     "Q544.96 580.97 549.54 576.4Q554.12 571.82 567.55 571.82H606.61Q620.04 571.82 624.62 576.4"
     "Q629.19 580.97 629.19 594.4Z")
pts, cur = [], (0, 0)
for cmd, nums in re.findall(r"([MVHQZ])([^MVHQZ]*)", D):
    v = [float(x) for x in nums.split()]
    if cmd == "M": cur = (v[0], v[1]); pts.append(cur)
    elif cmd == "V": cur = (cur[0], v[0]); pts.append(cur)
    elif cmd == "H": cur = (v[0], cur[1]); pts.append(cur)
    elif cmd == "Q":
        (x0, y0), (cx, cy), (x1, y1) = cur, (v[0], v[1]), (v[2], v[3])
        for i in range(1, 13):
            t = i / 12; u = 1 - t
            pts.append((u*u*x0 + 2*u*t*cx + t*t*x1, u*u*y0 + 2*u*t*cy + t*t*y1))
        cur = (x1, y1)
dedup = [p for i, p in enumerate(pts) if i == 0 or math.dist(p, pts[i - 1]) > 1e-3]
if math.dist(dedup[0], dedup[-1]) < 1e-3: dedup.pop()
U = 8.24 / 1024 * 1.2
outline = [((x - 512) * U, -(y - 512) * U) for x, y in dedup]
if sum(outline[i][0] * outline[(i + 1) % len(outline)][1] - outline[(i + 1) % len(outline)][0] * outline[i][1]
       for i in range(len(outline))) < 0:
    outline.reverse()
C = slab("C", outline, TOP - 0.1, TOP + float(O["raise_"]), bevel=0.07, segs=6, angle=30)
C.data.materials.append(plastic("enamel", (0.97, 0.97, 0.95, 1), finish="gloss"))

cam = camera(tilt=TILT)
studio(cam, gloss_at=(-3.0, 3.2), gloss_size=float(O["gsize"]), gloss=1000)
fit(cam, body, grid=FRAME * S, stretch=False) if FRAME else fit(cam, body)
render(OUT, RES, SAMPLES)

# Full-bleed art has no transparency: store it as RGB, and write the grey Debug copy from it.
if FRAME:
    img = bpy.data.images.load(OUT); px = list(img.pixels)
    scn = bpy.context.scene; st = scn.render.image_settings; st.color_mode = "RGB"; st.color_management = "OVERRIDE"
    st.view_settings.view_transform = "Standard"; st.view_settings.look = "None"; st.view_settings.exposure = 0
    img.save_render(OUT, scene=scn)
    if O["grey"]:
        for i in range(0, len(px), 4):
            y = 0.2126 * px[i] + 0.7152 * px[i + 1] + 0.0722 * px[i + 2]; px[i:i + 3] = (y, y, y)
        img.pixels = px; img.save_render(O["grey"], scene=scn)
