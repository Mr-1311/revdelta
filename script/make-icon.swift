// Turns a square image into a macOS app icon: the artwork clipped to the
// system's rounded square on a 1024 px transparent canvas, at every size
// an .icns needs.
//
//   swift script/make-icon.swift assets/revdelta-icon-red-green.png out.iconset
import AppKit
import SwiftUI

let args = CommandLine.arguments
guard args.count == 3, let source = NSImage(contentsOfFile: args[1]) else {
    FileHandle.standardError.write("usage: make-icon.swift <image> <out.iconset>\n".data(using: .utf8)!)
    exit(1)
}
let out = URL(fileURLWithPath: args[2])
try FileManager.default.createDirectory(at: out, withIntermediateDirectories: true)

// Apple's icon grid: an 824 px body centered on a 1024 px canvas.
let canvas: CGFloat = 1024
let body: CGFloat = 824
let radius: CGFloat = 185.4

func render(pixels: Int) -> Data {
    let rep = NSBitmapImageRep(
        bitmapDataPlanes: nil, pixelsWide: pixels, pixelsHigh: pixels,
        bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
        colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
    rep.size = NSSize(width: pixels, height: pixels)
    NSGraphicsContext.saveGraphicsState()
    let context = NSGraphicsContext(bitmapImageRep: rep)!
    NSGraphicsContext.current = context
    context.imageInterpolation = .high

    let scale = CGFloat(pixels) / canvas
    let inset = (canvas - body) / 2 * scale
    let rect = CGRect(x: inset, y: inset, width: body * scale, height: body * scale)
    let shape = RoundedRectangle(cornerRadius: radius * scale, style: .continuous).path(in: rect)
    context.cgContext.addPath(shape.cgPath)
    context.cgContext.clip()
    source.draw(in: rect, from: .zero, operation: .sourceOver, fraction: 1)

    NSGraphicsContext.restoreGraphicsState()
    return rep.representation(using: .png, properties: [:])!
}

for points in [16, 32, 128, 256, 512] {
    try render(pixels: points).write(to: out.appendingPathComponent("icon_\(points)x\(points).png"))
    try render(pixels: points * 2).write(to: out.appendingPathComponent("icon_\(points)x\(points)@2x.png"))
}
