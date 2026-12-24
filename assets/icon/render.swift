// Renders an SVG into a square PNG with the system SVG support, so generating icons needs no extra tools.
// Usage: swift render.swift <input.svg> <output.png> <pixels> [crop]
// `crop` is the margin, in SVG units of a 1024 canvas, removed from every side.

import AppKit

let arguments = CommandLine.arguments
guard arguments.count >= 4, let pixels = Int(arguments[3]) else {
    fputs("usage: render.swift <input.svg> <output.png> <pixels> [crop]\n", stderr)
    exit(2)
}
let crop = arguments.count > 4 ? (Double(arguments[4]) ?? 0) : 0

guard let image = NSImage(contentsOfFile: arguments[1]) else {
    fputs("cannot read \(arguments[1])\n", stderr)
    exit(1)
}
guard let bitmap = NSBitmapImageRep(
    bitmapDataPlanes: nil, pixelsWide: pixels, pixelsHigh: pixels, bitsPerSample: 8, samplesPerPixel: 4,
    hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0
) else {
    fputs("cannot allocate a \(pixels)px bitmap\n", stderr)
    exit(1)
}

let scale = Double(pixels) / (1024 - 2 * crop)
let side = 1024 * scale
NSGraphicsContext.saveGraphicsState()
NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: bitmap)
NSGraphicsContext.current?.imageInterpolation = .high
image.draw(in: NSRect(x: -crop * scale, y: -crop * scale, width: side, height: side))
NSGraphicsContext.restoreGraphicsState()

guard let png = bitmap.representation(using: .png, properties: [:]) else {
    fputs("cannot encode PNG\n", stderr)
    exit(1)
}
do {
    try png.write(to: URL(fileURLWithPath: arguments[2]))
} catch {
    fputs("cannot write \(arguments[2]): \(error)\n", stderr)
    exit(1)
}
