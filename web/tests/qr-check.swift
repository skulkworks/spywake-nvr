// A second reader for the pairing QR code, by hand only (not part of any suite): Apple's CoreImage QR detector reads a
// matrix written one row per line as 0 and 1 (1 for dark) and prints what it holds. Used to confirm the known answer
// in `qr.test.ts` when it was recorded. Run on a Mac:
//   DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer swift web/tests/qr-check.swift matrix.txt
import Foundation
import CoreImage
let text = try! String(contentsOfFile: CommandLine.arguments[1], encoding: .utf8)
let rows = text.split(separator: "\n").map { Array($0) }
let n = rows.count, scale = 8, quiet = 4
let size = (n + 2 * quiet) * scale
var pixels = [UInt8](repeating: 255, count: size * size)
for r in 0..<n { for c in 0..<n where rows[r][c] == "1" {
  for y in 0..<scale { for x in 0..<scale { pixels[((r + quiet) * scale + y) * size + (c + quiet) * scale + x] = 0 } }
} }
let data = Data(pixels)
let image = CIImage(bitmapData: data, bytesPerRow: size, size: CGSize(width: size, height: size), format: .L8, colorSpace: CGColorSpaceCreateDeviceGray())
let detector = CIDetector(ofType: CIDetectorTypeQRCode, context: nil, options: [CIDetectorAccuracy: CIDetectorAccuracyHigh])!
for f in detector.features(in: image) { if let q = f as? CIQRCodeFeature { print(q.messageString ?? "nil") } }
