// Usage: swift scripts/html-to-png.swift <in.html> <out.png> <width> <height>
// Renders a local HTML page with WebKit and saves a PNG (README screenshots).
import AppKit
import WebKit

let args = CommandLine.arguments
let (input, output) = (URL(fileURLWithPath: args[1]), URL(fileURLWithPath: args[2]))
let size = NSSize(width: Double(args[3])!, height: Double(args[4])!)

final class Shooter: NSObject, WKNavigationDelegate {
    let view = WKWebView(frame: NSRect(origin: .zero, size: size))
    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.3) {
            webView.takeSnapshot(with: nil) { image, error in
                guard let image, let tiff = image.tiffRepresentation,
                      let png = NSBitmapImageRep(data: tiff)?.representation(using: .png, properties: [:]) else {
                    fputs("snapshot failed: \(String(describing: error))\n", stderr); exit(1)
                }
                try! png.write(to: output)
                exit(0)
            }
        }
    }
}

let app = NSApplication.shared
let shooter = Shooter()
let window = NSWindow(contentRect: shooter.view.frame, styleMask: [.borderless], backing: .buffered, defer: false)
window.contentView = shooter.view
shooter.view.navigationDelegate = shooter
shooter.view.loadFileURL(input, allowingReadAccessTo: input.deletingLastPathComponent())
app.run()
