// Render the DeskDive folded pointer at native icon and status item sizes.
import AppKit

let destination = URL(fileURLWithPath: CommandLine.arguments[1])
func render(_ size: Int, _ name: String, template: Bool = false) throws {
    let bitmap = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: size, pixelsHigh: size,
        bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
        colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
    NSGraphicsContext.saveGraphicsState()
    let context = NSGraphicsContext(bitmapImageRep: bitmap)!
    NSGraphicsContext.current = context
    defer { NSGraphicsContext.restoreGraphicsState() }
    let scale = CGFloat(size) / 1024
    context.cgContext.scaleBy(x: scale, y: scale)
    if !template {
        let tile = NSBezierPath(roundedRect: NSRect(x: 100, y: 100, width: 824, height: 824),
                                xRadius: 190, yRadius: 190)
        let shadow = NSShadow()
        shadow.shadowColor = NSColor.black.withAlphaComponent(0.25)
        shadow.shadowOffset = NSSize(width: 0, height: -16)
        shadow.shadowBlurRadius = CGFloat(size) * 0.026
        NSGraphicsContext.saveGraphicsState()
        shadow.set()
        NSColor.white.setFill()
        tile.fill()
        NSGraphicsContext.restoreGraphicsState()
        NSGradient(starting: .white, ending: NSColor(white: 0.91, alpha: 1))!.draw(in: tile, angle: -90)
    }
    let margin: CGFloat = template ? 68 : 229
    func point(_ x: CGFloat, _ y: CGFloat) -> NSPoint {
        let width = 1024 - 2 * margin
        return NSPoint(x: margin + x * width, y: margin + y * width)
    }
    let wing = point(0, 0.435), fold = point(0.435, 0.565)
    let top = point(0.66, 1), tip = point(1, 0)
    func polygon(_ points: [NSPoint], _ color: NSColor) {
        let path = NSBezierPath()
        path.move(to: points[0])
        for p in points.dropFirst() { path.line(to: p) }
        path.close()
        color.setFill()
        path.fill()
    }
    polygon([wing, fold, top, tip], template ? .black :
        NSColor(srgbRed: 0.88, green: 0.31, blue: 0.15, alpha: 1))
    if !template {
        polygon([fold, top, tip], NSColor(srgbRed: 0.68, green: 0.21, blue: 0.10, alpha: 1))
    }
    try bitmap.representation(using: .png, properties: [:])!.write(to: destination.appendingPathComponent(name))
}
for size in [16, 32, 128, 256, 512] {
    let base = "DeskDive.iconset/icon_\(size)x\(size)"
    try render(size, base + ".png")
    try render(size * 2, base + "@2x.png")
}
try render(18, "DeskDiveTemplate.png", template: true)
try render(36, "DeskDiveTemplate@2x.png", template: true)
