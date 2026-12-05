import Foundation
import Vision
import ImageIO

struct NormFrame: Encodable {
    let x: Double
    let y: Double
    let w: Double
    let h: Double
}

struct Detection: Encodable {
    let text: String
    let confidence: Float
    let kind: String
    let normFrame: NormFrame
}

guard CommandLine.arguments.count >= 2 else {
    fputs("Usage: apple-vision-ocr <imagePath>\n", stderr)
    exit(2)
}

let imagePath = CommandLine.arguments[1]
let url = URL(fileURLWithPath: imagePath)

guard let source = CGImageSourceCreateWithURL(url as CFURL, nil),
      let cgImage = CGImageSourceCreateImageAtIndex(source, 0, nil) else {
    fputs("Failed to load image: \(imagePath)\n", stderr)
    exit(1)
}

let request = VNRecognizeTextRequest()
request.recognitionLevel = .accurate
request.usesLanguageCorrection = true
request.recognitionLanguages = ["ko-KR", "en-US"]

let handler = VNImageRequestHandler(cgImage: cgImage, options: [:])
do {
    try handler.perform([request])
} catch {
    fputs("Vision OCR failed: \(error.localizedDescription)\n", stderr)
    exit(1)
}

let observations = request.results ?? []
var detections: [Detection] = []
detections.reserveCapacity(observations.count)

for obs in observations {
    guard let best = obs.topCandidates(1).first else { continue }
    let text = best.string.trimmingCharacters(in: .whitespacesAndNewlines)
    if text.isEmpty { continue }
    let box = obs.boundingBox
    // Vision uses normalized bottom-left origin; convert to top-left origin [0..1].
    let topY = max(0.0, min(1.0, 1.0 - Double(box.origin.y) - Double(box.size.height)))
    let frame = NormFrame(
        x: max(0.0, min(1.0, Double(box.origin.x))),
        y: topY,
        w: max(0.0, min(1.0, Double(box.size.width))),
        h: max(0.0, min(1.0, Double(box.size.height)))
    )
    detections.append(Detection(text: text, confidence: best.confidence, kind: "ocr", normFrame: frame))
}

let encoder = JSONEncoder()
if let data = try? encoder.encode(detections), let json = String(data: data, encoding: .utf8) {
    print(json)
} else {
    print("[]")
}
