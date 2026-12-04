import CoreGraphics
import Testing
@testable import Couchjet

/// Where the 16:9 picture sits for each fit, and how a pinch moves it.
struct PictureFitTests {
    private let iPad = CGSize(width: 1024, height: 768)        // 4:3
    private let iPhone = CGSize(width: 852, height: 393)       // 19.5:9
    private let ultrawide = CGSize(width: 3440, height: 1440)  // 21:9
    private let mac16x10 = CGSize(width: 1728, height: 1080)
    private let tv = CGSize(width: 1920, height: 1080)

    private func near(_ a: CGFloat, _ b: CGFloat, _ tolerance: CGFloat = 0.001) -> Bool { abs(a - b) < tolerance }

    /// How much of the picture is cut off at its left (or top) edge, as a share of its width (height).
    private func trim(_ picture: CGRect, in size: CGSize) -> (x: CGFloat, y: CGFloat) {
        (max(0, -picture.minX) / picture.width, max(0, -picture.minY) / picture.height)
    }

    @Test func fitShowsTheWholePictureCentred() {
        for size in [iPad, iPhone, ultrawide, mac16x10, tv] {
            let r = PictureGeometry.pictureRect(in: size, fit: .fit)
            #expect(r.minX >= -0.001 && r.minY >= -0.001 && r.maxX <= size.width + 0.001 && r.maxY <= size.height + 0.001)
            #expect(near(r.width / r.height, 16 / 9))
            #expect(near(r.midX, size.width / 2) && near(r.midY, size.height / 2))
            // Touches two opposite edges.
            #expect(near(r.width, size.width) || near(r.height, size.height))
        }
    }

    @Test func fillCoversTheScreen() {
        for size in [iPad, iPhone, ultrawide, mac16x10, tv] {
            let r = PictureGeometry.pictureRect(in: size, fit: .fill)
            #expect(r.minX <= 0.001 && r.minY <= 0.001 && r.maxX >= size.width - 0.001 && r.maxY >= size.height - 0.001)
            #expect(near(r.width, size.width) || near(r.height, size.height))
        }
        // A 4:3 iPad loses an eighth of the picture's width at each side.
        #expect(near(trim(PictureGeometry.pictureRect(in: iPad, fit: .fill), in: iPad).x, 0.125))
    }

    @Test func safeZoomNeverTrimsMoreThanTheCap() {
        for size in [iPad, iPhone, ultrawide, mac16x10, tv] {
            let r = PictureGeometry.pictureRect(in: size, fit: .safeZoom)
            let t = trim(r, in: size)
            #expect(t.x <= PictureGeometry.safeTrim + 0.0001 && t.y <= PictureGeometry.safeTrim + 0.0001)
            #expect(r.width >= PictureGeometry.pictureRect(in: size, fit: .fit).width - 0.001)
            #expect(r.width <= PictureGeometry.pictureRect(in: size, fit: .fill).width + 0.001)
        }
        #expect(PictureGeometry.safeTrim == 0.05)
        // A 16:10 Mac needs exactly the cap: no bars, as with Fill.
        let mac = PictureGeometry.pictureRect(in: mac16x10, fit: .safeZoom)
        #expect(mac.minY <= 0.001 && mac.maxY >= 1080 - 0.001)
        // The iPad and the iPhone stop at the cap and keep thinner bars.
        let pad = PictureGeometry.pictureRect(in: iPad, fit: .safeZoom)
        #expect(near(trim(pad, in: iPad).x, 0.05) && pad.minY > 0)
        #expect(pad.height > PictureGeometry.pictureRect(in: iPad, fit: .fit).height)
        let phone = PictureGeometry.pictureRect(in: iPhone, fit: .safeZoom)
        #expect(near(trim(phone, in: iPhone).y, 0.05) && phone.minX > 0)
        // A 16:9 screen is the same in every fit.
        #expect(PictureGeometry.pictureRect(in: tv, fit: .safeZoom) == PictureGeometry.pictureRect(in: tv, fit: .fit))
    }

    @Test func layerShowsTheOnScreenPartOfAFullSizeDrawable() throws {
        let fit = try #require(PictureGeometry.layer(in: iPad, fit: .fit, zoom: .none, pixelScale: 2))
        #expect(fit.drawable == CGSize(width: 2048, height: 1152))
        #expect(fit.contentsRect == CGRect(x: 0, y: 0, width: 1, height: 1))

        let fill = try #require(PictureGeometry.layer(in: iPad, fit: .fill, zoom: .none, pixelScale: 2))
        // Drawn at the size it is shown, so the crop costs no scaling.
        #expect(near(fill.drawable.height, 1536) && near(fill.drawable.width, (768 * 16 / 9 * 2).rounded()))
        #expect(near(fill.contentsRect.minX, 0.125) && near(fill.contentsRect.width, 0.75))
        #expect(near(fill.contentsRect.minY, 0) && near(fill.contentsRect.height, 1))
        // What is shown has the view's shape, so `resizeAspect` lays it over the whole view.
        #expect(near(fill.drawable.width * fill.contentsRect.width / (fill.drawable.height * fill.contentsRect.height),
                     iPad.width / iPad.height, 0.01))

        #expect(PictureGeometry.layer(in: .zero, fit: .fit, zoom: .none, pixelScale: 2) == nil)
    }

    @Test func pinchStaysBetweenOneAndTwoTimes() {
        let big = PictureGeometry.clamped(PictureZoom(scale: 5), in: iPad, fit: .fit)
        #expect(big.scale == 2)
        let small = PictureGeometry.clamped(PictureZoom(scale: 0.3), in: iPad, fit: .fit)
        #expect(small.scale == 1)
        #expect(!small.isZoomed && big.isZoomed)
    }

    @Test func panKeepsTheScreenCoveredAndBarsEven() {
        // Fit on an iPad at 1.2x: wider than the screen, still shorter than it.
        let z = PictureGeometry.clamped(PictureZoom(scale: 1.2, offset: CGSize(width: 1000, height: 300)),
                                        in: iPad, fit: .fit)
        #expect(near(z.offset.width, (1024 * 1.2 - 1024) / 2))
        #expect(z.offset.height == 0)
        let r = PictureGeometry.zoomedRect(in: iPad, fit: .fit, zoom: z)
        #expect(near(r.minX, 0) && r.maxX > 1024)
        // Unzoomed, Fill stays centred: its trim is even on both sides.
        let fill = PictureGeometry.clamped(PictureZoom(scale: 1, offset: CGSize(width: -999, height: 0)),
                                           in: iPad, fit: .fill)
        #expect(fill == .none)
    }

    @Test func pinchZoomsAboutTheFingers() {
        let anchor = CGPoint(x: 900, y: 300)
        let before = PictureGeometry.zoomedRect(in: iPad, fit: .fill, zoom: .none)
        // Where the anchor is in the picture, as a share of its size.
        let u = (anchor.x - before.minX) / before.width, v = (anchor.y - before.minY) / before.height
        let z = PictureGeometry.zoom(.none, to: 1.5, about: anchor, in: iPad, fit: .fill)
        let after = PictureGeometry.zoomedRect(in: iPad, fit: .fill, zoom: z)
        #expect(near(after.minX + u * after.width, anchor.x, 0.01))
        #expect(near(after.minY + v * after.height, anchor.y, 0.01))

        // The layer then shows that part: the anchor's picture point stays at the anchor.
        let layer = PictureGeometry.layer(in: iPad, fit: .fill, zoom: z, pixelScale: 1)!
        let c = layer.contentsRect
        #expect(near((u - c.minX) / c.width * iPad.width, anchor.x, 0.01))
        #expect(near((v - c.minY) / c.height * iPad.height, anchor.y, 0.01))

        // Back to 1x is the plain fit, wherever the fingers are.
        let back = PictureGeometry.zoom(z, to: 1, about: CGPoint(x: 10, y: 10), in: iPad, fit: .fill)
        #expect(back.scale == 1)
        #expect(PictureGeometry.zoomedRect(in: iPad, fit: .fill, zoom: back) == before)
    }
}
