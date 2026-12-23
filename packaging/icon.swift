// Draws the app icon: swift packaging/icon.swift packaging/icon.png
import AppKit
let size = 1024.0
let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: Int(size), pixelsHigh: Int(size), bitsPerSample: 8,
    samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
let plate = NSBezierPath(roundedRect: NSRect(x: 100, y: 100, width: 824, height: 824), xRadius: 185, yRadius: 185)
NSGradient(starting: NSColor(red: 0.07, green: 0.55, blue: 0.52, alpha: 1),
    ending: NSColor(red: 0.04, green: 0.20, blue: 0.30, alpha: 1))!.draw(in: plate, angle: -70)
// An H whose bar is an arrow: a request on its way.
NSColor.white.setStroke()
let lines = NSBezierPath()
lines.lineWidth = 84
lines.lineCapStyle = .round
lines.lineJoinStyle = .round
for x in [340.0, 684.0] {
    lines.move(to: NSPoint(x: x, y: 300))
    lines.line(to: NSPoint(x: x, y: 724))
}
lines.move(to: NSPoint(x: 340, y: 512))
lines.line(to: NSPoint(x: 560, y: 512))
lines.move(to: NSPoint(x: 490, y: 600))
lines.line(to: NSPoint(x: 578, y: 512))
lines.line(to: NSPoint(x: 490, y: 424))
lines.stroke()
try rep.representation(using: .png, properties: [:])!.write(to: URL(fileURLWithPath: CommandLine.arguments[1]))
