// Renders the DMG window background: an abstract dusk sky in GTA VI's colours behind the site
// hero's reeded glass, with an arrow from the app to the Applications shortcut. Writes
// background.png (1x) and background@2x.png next to this file. Run: swift apps/apple/dmg/make-background.swift
//
// The layout constants must match make-dmg.sh (window size and icon centres, in points).
import CoreGraphics
import Foundation
import ImageIO
import UniformTypeIdentifiers

let width = 660.0, height = 400.0
let appCentre = CGPoint(x: 170, y: 190), appsCentre = CGPoint(x: 490, y: 190)  // y from the top

func smoothstep(_ a: Double, _ b: Double, _ x: Double) -> Double {
  let t = min(max((x - a) / (b - a), 0), 1)
  return t * t * (3 - 2 * t)
}

// A fixed seed, so the grain is the same on every run and the PNG only changes with the design.
var seed: UInt64 = 0x9E37_79B9_7F4A_7C15
func noise() -> Double {
  seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17
  return Double(seed % 10_000) / 10_000 - 0.5
}

// An abstract Vice City dusk: violet sky at the top, through lavender, to the pink and peach
// horizon the labels sit on, with thin pink cloud streaks drifting across the upper sky.
// Colours sampled from the site's GTA VI art.
let stops: [(Double, (Double, Double, Double))] = [
  (0.00, (0.20, 0.17, 0.47)),  // deep violet
  (0.38, (0.42, 0.35, 0.74)),  // violet
  (0.58, (0.66, 0.50, 0.83)),  // lavender
  (0.74, (0.93, 0.62, 0.79)),  // pink horizon
  (0.90, (1.00, 0.77, 0.67)),  // peach
  (1.00, (1.00, 0.84, 0.70)),
]

func sky(_ t: Double) -> (Double, Double, Double) {
  let t = min(max(t, 0), 1)
  for i in 1..<stops.count where t <= stops[i].0 {
    let (t0, a) = stops[i - 1], (t1, b) = stops[i]
    let k = smoothstep(0, 1, (t - t0) / (t1 - t0))
    return (a.0 + (b.0 - a.0) * k, a.1 + (b.1 - a.1) * k, a.2 + (b.2 - a.2) * k)
  }
  return stops.last!.1
}

func colour(x: Double, y: Double) -> (Double, Double, Double) {
  let nx = x / width, ny = y / height
  // The horizon dips a little to the left, where the glow is warmest.
  var (r, g, b) = sky(ny + 0.08 * (0.5 - nx) * ny)
  // Cloud streaks: thin, soft-edged, rising to the right, fading out towards the horizon.
  var streak = 0.0
  for (base, rise, thick, amount) in [(0.30, 0.22, 0.0007, 0.30), (0.44, 0.30, 0.0004, 0.22), (0.16, 0.12, 0.0003, 0.18)] {
    let d = ny - (base - rise * nx + 0.02 * sin(nx * 7))
    streak += amount * exp(-d * d / thick) * smoothstep(0.0, 0.25, nx) * smoothstep(1.0, 0.6, nx)
  }
  streak *= 1 - smoothstep(0.45, 0.65, ny)
  r += (0.96 - r) * streak; g += (0.62 - g) * streak; b += (0.84 - b) * streak
  // The top corners sink a little darker, so the sky has depth.
  let dim = 0.22 * smoothstep(0.45, 0.85, hypot(nx - 0.5, ny * 1.2)) * (1 - ny)
  return (r * (1 - dim), g * (1 - dim), b * (1 - dim))
}

// The site hero's reeded glass (site/src/lib/gloss.frag.ts), toned down so the sky leads: 30 pt
// vertical ribs, each showing 1.8 ribs' worth of the sky squeezed into it (the hero uses 3.2), a
// touch brighter towards its right side, with a faint seam on its left edge.
let rib = 30.0
func glass(x: Double, y: Double) -> (Double, Double, Double) {
  let f = (x / rib).truncatingRemainder(dividingBy: 1)
  let behind = ((x / rib).rounded(.down) + 0.5 + (f - 0.5) * 1.8) * rib
  let (r, g, b) = colour(x: behind, y: y)
  let seam = exp(-pow(f * rib / 1.1, 2))
  // Each rib is a rounded reed: a little darker where it turns away at both edges.
  let k = (0.95 + 0.08 * f) * (1 - 0.12 * seam) * (0.96 + 0.05 * sin(.pi * f))
  // A specular line near each rib's right edge, brightest along a diagonal sweep of light from
  // the upper left, so the glass catches light without the ribs getting louder.
  let nx = x / width, ny = y / height
  let sweep = exp(-pow(nx + 0.7 * ny - 0.62, 2) / 0.06)
  let spec = exp(-pow((f - 0.72) / 0.16, 2)) * (0.03 + 0.13 * sweep) * (1 - smoothstep(0.6, 0.95, ny))
  // A soft sheen over the whole pane along the same sweep.
  let sheen = 0.10 * sweep
  let lift = spec + sheen
  return (
    r * k + (1 - r * k) * lift + 0.012 * f,
    g * k + (1 - g * k) * lift + 0.012 * f,
    b * k + (1 - b * k) * lift + 0.012 * f)
}

func render(scale: Double) -> CGImage {
  let w = Int(width * scale), h = Int(height * scale)
  var pixels = [UInt8](repeating: 255, count: w * h * 4)
  for py in 0..<h {
    for px in 0..<w {
      let x = (Double(px) + 0.5) / scale, y = (Double(py) + 0.5) / scale  // points, y from the top
      let (r, g, b) = glass(x: x, y: y)
      let n = noise() * 0.06
      let i = (py * w + px) * 4
      pixels[i] = UInt8(min(max(r + n, 0), 1) * 255)
      pixels[i + 1] = UInt8(min(max(g + n, 0), 1) * 255)
      pixels[i + 2] = UInt8(min(max(b + n, 0), 1) * 255)
    }
  }
  let space = CGColorSpace(name: CGColorSpace.sRGB)!
  let ctx = CGContext(
    data: &pixels, width: w, height: h, bitsPerComponent: 8, bytesPerRow: w * 4, space: space,
    bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue)!

  // The arrow: a shaft and an open head with round caps, white, with a tight shadow cast down.
  ctx.scaleBy(x: scale, y: scale)
  ctx.translateBy(x: 0, y: height)
  ctx.scaleBy(x: 1, y: -1)  // draw with y from the top, like Finder's icon positions
  // The folder is drawn wider than the app's squircle, so the arrow sits 4 pt left of the
  // midpoint to leave the same gap (about 45 pt) to each drawn shape.
  let y = appCentre.y, start = appCentre.x + 100, end = appsCentre.x - 108, head = 20.0
  let path = CGMutablePath()
  path.move(to: CGPoint(x: start, y: y))
  path.addLine(to: CGPoint(x: end, y: y))
  path.move(to: CGPoint(x: end - head, y: y - head))
  path.addLine(to: CGPoint(x: end, y: y))
  path.addLine(to: CGPoint(x: end - head, y: y + head))
  ctx.setShadow(
    offset: CGSize(width: 0, height: -2 * scale), blur: 3 * scale,
    color: CGColor(srgbRed: 0.22, green: 0.10, blue: 0.40, alpha: 0.4))
  ctx.setStrokeColor(CGColor(srgbRed: 1, green: 1, blue: 1, alpha: 0.94))
  ctx.setLineWidth(8)
  ctx.setLineCap(.round)
  ctx.setLineJoin(.round)
  ctx.addPath(path)
  ctx.strokePath()
  return ctx.makeImage()!
}

// Finder draws the labels black in light mode and, as far as we know, white in dark mode, so
// report both contrasts under each label (WCAG: 4.5 or more reads comfortably).
func linear(_ c: Double) -> Double { c <= 0.04045 ? c / 12.92 : pow((c + 0.055) / 1.055, 2.4) }
for (label, centre) in [("app", appCentre), ("Applications", appsCentre)] {
  var sum = 0.0, count = 0.0
  for dx in stride(from: -50.0, through: 50, by: 2) {
    for dy in stride(from: 80.0, through: 100, by: 2) {
      let (r, g, b) = glass(x: centre.x + dx, y: centre.y + dy)
      sum += 0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b); count += 1
    }
  }
  let lum = sum / count
  print(String(format: "%@ label: black %.1f:1, white %.1f:1", label, (lum + 0.05) / 0.05, 1.05 / (lum + 0.05)))
}

let dir = URL(fileURLWithPath: CommandLine.arguments[0]).deletingLastPathComponent()
for (scale, name) in [(1.0, "background.png"), (2.0, "background@2x.png")] {
  let url = dir.appendingPathComponent(name)
  let dest = CGImageDestinationCreateWithURL(url as CFURL, UTType.png.identifier as CFString, 1, nil)!
  CGImageDestinationAddImage(dest, render(scale: scale), [kCGImagePropertyDPIWidth: 72 * scale, kCGImagePropertyDPIHeight: 72 * scale] as CFDictionary)
  CGImageDestinationFinalize(dest)
  print(url.path)
}
