// iOS のアイコン（角の無い 1024px の正方形）から、macOS のアイコンの形を作る。
// macOS のアイコンは自分で角を丸め、周りに余白をとる（1024px の中に 824px の角丸の四角）。
//
//   swift rounded-icon.swift <入力.png> <出力.png>
import AppKit

let arguments = CommandLine.arguments
guard arguments.count == 3, let source = NSImage(contentsOfFile: arguments[1]) else {
    FileHandle.standardError.write("usage: rounded-icon.swift <input.png> <output.png>\n".data(using: .utf8)!)
    exit(2)
}

let size = 1024
let inset = 100.0
let radius = 185.4
let rect = CGRect(x: inset, y: inset, width: Double(size) - inset * 2, height: Double(size) - inset * 2)
guard let bitmap = NSBitmapImageRep(
    bitmapDataPlanes: nil, pixelsWide: size, pixelsHigh: size, bitsPerSample: 8,
    samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB,
    bytesPerRow: 0, bitsPerPixel: 0),
    let context = NSGraphicsContext(bitmapImageRep: bitmap)
else { exit(1) }

NSGraphicsContext.saveGraphicsState()
NSGraphicsContext.current = context
NSBezierPath(roundedRect: rect, xRadius: radius, yRadius: radius).addClip()
source.draw(in: rect, from: .zero, operation: .sourceOver, fraction: 1)
NSGraphicsContext.restoreGraphicsState()

guard let png = bitmap.representation(using: .png, properties: [:]) else { exit(1) }
try png.write(to: URL(fileURLWithPath: arguments[2]))
