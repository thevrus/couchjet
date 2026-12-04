import CoreGraphics

/// How the 16:9 picture meets a screen of another shape (`SettingKey.pictureFit`).
enum PictureFit: String, CaseIterable, Identifiable {
    /// The whole picture, with black bars where the shapes differ.
    case fit
    /// Covers the screen and trims what hangs over.
    case fill
    /// Enlarged until the bars go, but trims no more than `PictureGeometry.safeTrim` per edge.
    case safeZoom

    var id: Self { self }

    var title: String {
        switch self {
        case .fit: "Fit"
        case .fill: "Fill"
        case .safeZoom: "Safe zoom"
        }
    }

    /// The setting's description.
    var note: String {
        switch self {
        case .fit: "Shows the whole picture. Black bars fill the rest of the screen."
        case .fill: "Fills the screen and trims the edges of the picture."
        case .safeZoom: "Enlarges the picture to hide most of the bars, but keeps scores and maps on screen."
        }
    }
}

/// A pinch on top of the fit: how much bigger, and how far the picture was moved, in points.
struct PictureZoom: Equatable {
    var scale: CGFloat = 1
    var offset: CGSize = .zero

    static let none = PictureZoom()
    static let range: ClosedRange<CGFloat> = 1...2

    var isZoomed: Bool { scale > 1.001 }
}

/// Where the picture sits in its view. Pure, so the layer (`VideoLayerView`) and the gestures
/// (`StreamView`) agree on it and the tests can check it.
///
/// The layer shows it without a pass of its own: the drawable is sized to the picture as laid
/// out (the presenter draws into it at its real size, as it does for Fit), and `contentsRect`
/// picks the part of it that is on screen, which `resizeAspect` lays over the view.
enum PictureGeometry {
    static let aspect: CGFloat = 16 / 9

    /// Safe zoom trims at most 5% of the picture at each edge. Console games keep their HUD inside
    /// the title-safe area, the inner 90% of the picture (5% per edge), so a trim up to that line
    /// leaves scores, maps and prompts whole. A 16:10 Mac loses its bars entirely (it needs exactly
    /// 5%); a 4:3 iPad and an iPhone keep thinner ones.
    static let safeTrim: CGFloat = 0.05

    /// The whole picture's rect in a view of `size`, centred, before any pinch. In Fill and Safe
    /// zoom it hangs over the view's edges.
    static func pictureRect(in size: CGSize, fit: PictureFit) -> CGRect {
        guard size.width > 0, size.height > 0 else { return .zero }
        // Picture heights, in points, at which it fits the width or the height.
        let byWidth = size.width / aspect, byHeight = size.height
        let height = switch fit {
        case .fit: min(byWidth, byHeight)
        case .fill: max(byWidth, byHeight)
        case .safeZoom: min(max(byWidth, byHeight), min(byWidth, byHeight) / (1 - 2 * safeTrim))
        }
        let width = height * aspect
        return CGRect(x: (size.width - width) / 2, y: (size.height - height) / 2, width: width, height: height)
    }

    /// The picture's rect with `zoom` applied, its offset held to what keeps it in view.
    static func zoomedRect(in size: CGSize, fit: PictureFit, zoom: PictureZoom) -> CGRect {
        let base = pictureRect(in: size, fit: fit)
        let z = clamped(zoom, in: size, fit: fit)
        let width = base.width * z.scale, height = base.height * z.scale
        return CGRect(x: (size.width - width) / 2 + z.offset.width,
                      y: (size.height - height) / 2 + z.offset.height,
                      width: width, height: height)
    }

    /// `zoom` with its scale in `PictureZoom.range` and its offset no further than keeps the view
    /// covered on an axis where the picture is bigger than the view; centred on an axis where it
    /// is not, so its bars stay even. Unzoomed is always the plain fit, centred, as Fill and Safe
    /// zoom trim evenly.
    static func clamped(_ zoom: PictureZoom, in size: CGSize, fit: PictureFit) -> PictureZoom {
        let base = pictureRect(in: size, fit: fit)
        let scale = min(max(zoom.scale, PictureZoom.range.lowerBound), PictureZoom.range.upperBound)
        guard PictureZoom(scale: scale).isZoomed else { return .none }
        func hold(_ offset: CGFloat, _ picture: CGFloat, _ view: CGFloat) -> CGFloat {
            let slack = max(0, (picture * scale - view) / 2)
            return min(max(offset, -slack), slack)
        }
        return PictureZoom(scale: scale,
                           offset: CGSize(width: hold(zoom.offset.width, base.width, size.width),
                                          height: hold(zoom.offset.height, base.height, size.height)))
    }

    /// `zoom` changed to `scale` about `anchor` (a point in the view), so the part of the picture
    /// under the fingers stays under them.
    static func zoom(_ zoom: PictureZoom, to scale: CGFloat, about anchor: CGPoint,
                     in size: CGSize, fit: PictureFit) -> PictureZoom {
        let from = clamped(zoom, in: size, fit: fit)
        let to = min(max(scale, PictureZoom.range.lowerBound), PictureZoom.range.upperBound)
        let ratio = to / from.scale
        // From the anchor to the picture's centre, which the ratio stretches.
        let dx = size.width / 2 + from.offset.width - anchor.x
        let dy = size.height / 2 + from.offset.height - anchor.y
        let offset = CGSize(width: anchor.x + dx * ratio - size.width / 2,
                            height: anchor.y + dy * ratio - size.height / 2)
        return clamped(PictureZoom(scale: to, offset: offset), in: size, fit: fit)
    }

    /// What the layer is set to: the drawable's size in pixels (the picture before any pinch, at
    /// `pixelScale`), and the part of the drawable on screen in unit coordinates (top left
    /// origin), for `contentsRect`. Nil while the view has no size.
    static func layer(in size: CGSize, fit: PictureFit, zoom: PictureZoom,
                      pixelScale: CGFloat) -> (drawable: CGSize, contentsRect: CGRect)? {
        let base = pictureRect(in: size, fit: fit)
        guard base.width >= 1 else { return nil }
        let drawable = CGSize(width: (base.width * pixelScale).rounded(),
                              height: (base.height * pixelScale).rounded())
        let picture = zoomedRect(in: size, fit: fit, zoom: zoom)
        let shown = picture.intersection(CGRect(origin: .zero, size: size))
        guard !shown.isNull, shown.width > 0, shown.height > 0 else { return nil }
        let unit = CGRect(x: (shown.minX - picture.minX) / picture.width,
                          y: (shown.minY - picture.minY) / picture.height,
                          width: shown.width / picture.width,
                          height: shown.height / picture.height)
        return (drawable, unit)
    }
}
