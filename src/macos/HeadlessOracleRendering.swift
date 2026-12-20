#if CITO_HEADLESS_ORACLE
import AppKit

extension Companion {
    // Headless inspection projects real AppKit objects; it does not synthesize a parallel menu model.
    func renderPNG(surface: String, path: String) {
        let view: NSView
        if surface == "settings", let content = settingsInteractionWindow?.contentView { view = content }
        else if surface == "directory", let content = directoryInteractionWindow?.contentView { view = content }
        else if surface == "menu", let viewport = menuPopover.contentViewController?.view { view = viewport }
        else { diagnostic("render failed: unavailable surface " + surface); return }
        // Behind-window effects cannot sample a desktop in an offscreen panel.
        // Substitute the declared appearance backdrop only for capture, restoring
        // the live material and its root fill before returning to event handling.
        let effects = view.subviews.compactMap { $0 as? NSVisualEffectView }
        let effectVisibility = effects.map { $0.isHidden }
        let surface = view as? SurfaceView
        let originalFill = surface?.fillColor
        effects.forEach { $0.isHidden = true }
        surface?.fillColor = CitoPalette.surfaceBackground
        defer {
            for (effect, hidden) in zip(effects, effectVisibility) { effect.isHidden = hidden }
            if let fill = originalFill { surface?.fillColor = fill }
        }
        guard let bitmap=NSBitmapImageRep(bitmapDataPlanes:nil,pixelsWide:Int(view.bounds.width*2),pixelsHigh:Int(view.bounds.height*2),bitsPerSample:8,samplesPerPixel:4,hasAlpha:true,isPlanar:false,colorSpaceName:.deviceRGB,bytesPerRow:0,bitsPerPixel:0) else { diagnostic("render failed: bitmap allocation"); return }
        bitmap.size=view.bounds.size
        // Offscreen visual effects have no desktop to sample. Provide the same opaque
        // Light/Dark backing used by the contrast oracle, then composite real AppKit drawing.
        view.effectiveAppearance.performAsCurrentDrawingAppearance {
            NSGraphicsContext.saveGraphicsState()
            NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: bitmap)
            NSGraphicsContext.current?.cgContext.scaleBy(x: 2, y: 2)
            CitoPalette.surfaceBackground.setFill()
            view.bounds.fill()
            NSGraphicsContext.restoreGraphicsState()
            view.cacheDisplay(in:view.bounds,to:bitmap)
        }
        // Clip into a separate buffer: drawing a CGImage back into its own backing
        // store aliases pixels. The bitmap CGContext uses pixel coordinates, so
        // scale once to express the rounded path and image rectangle in points.
        let imageRect = NSRect(origin: .zero, size: view.bounds.size)
        guard let captured=bitmap.cgImage,
              let outputBitmap=NSBitmapImageRep(bitmapDataPlanes:nil,pixelsWide:bitmap.pixelsWide,pixelsHigh:bitmap.pixelsHigh,bitsPerSample:8,samplesPerPixel:4,hasAlpha:true,isPlanar:false,colorSpaceName:.deviceRGB,bytesPerRow:0,bitsPerPixel:0),
              let context=NSGraphicsContext(bitmapImageRep:outputBitmap)?.cgContext else { diagnostic("render failed: output bitmap allocation"); return }
        outputBitmap.size=imageRect.size
        context.clear(CGRect(x:0,y:0,width:outputBitmap.pixelsWide,height:outputBitmap.pixelsHigh))
        context.scaleBy(x:2,y:2)
        let radius = view.layer?.cornerRadius ?? 10
        context.addPath(CGPath(roundedRect:imageRect,cornerWidth:radius,cornerHeight:radius,transform:nil)); context.clip()
        context.draw(captured,in:imageRect)
        writePNG(outputBitmap, to: path)
    }

    func renderSocialCard(path: String, logo: String) {
        let width = 1200, height = 630
        guard let logoImage = NSImage(contentsOfFile: logo),
              let bitmap = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: width, pixelsHigh: height,
                  bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
                  colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0),
              let context = NSGraphicsContext(bitmapImageRep: bitmap) else {
            diagnostic("render failed: social card inputs or bitmap allocation"); return
        }
        func rect(_ x: CGFloat, _ top: CGFloat, _ w: CGFloat, _ h: CGFloat) -> NSRect {
            NSRect(x: x, y: CGFloat(height) - top - h, width: w, height: h)
        }
        func label(_ text: String, _ x: CGFloat, _ top: CGFloat, _ font: NSFont, _ color: NSColor) {
            let attributes: [NSAttributedString.Key: Any] = [.font: font, .foregroundColor: color]
            let string = text as NSString
            string.draw(at: rect(x, top, 0, string.size(withAttributes: attributes).height).origin, withAttributes: attributes)
        }
        NSGraphicsContext.saveGraphicsState()
        NSGraphicsContext.current = context
        context.imageInterpolation = .high
        NSColor(srgbRed: 0.07, green: 0.08, blue: 0.11, alpha: 1).setFill()
        rect(0, 0, CGFloat(width), CGFloat(height)).fill()
        let accent = NSColor(srgbRed: 0.70, green: 0.82, blue: 1, alpha: 1)
        logoImage.draw(in: rect(64, 42, 60, 60))
        label("Cito", 140, 49, .systemFont(ofSize: 36, weight: .bold), .white)
        let headline = NSFont.systemFont(ofSize: 72, weight: .bold)
        label("Send a signal.", 64, 128, headline, .white)
        label("Wake the right session.", 64, 204, headline, .white)
        label("Send signals between coding agents and people.", 68, 312,
              .systemFont(ofSize: 38, weight: .medium), accent)

        NSColor(srgbRed: 0.14, green: 0.21, blue: 0.32, alpha: 1).setFill()
        NSBezierPath(roundedRect: rect(64, 416, 1072, 154), xRadius: 24, yRadius: 24).fill()
        label("Reply from your Mac or chat", 104, 439, .systemFont(ofSize: 44, weight: .bold), .white)
        label("Your reply wakes the session that asked.", 106, 508, .systemFont(ofSize: 32), accent)
        NSGraphicsContext.restoreGraphicsState()
        writePNG(bitmap, to: path)
    }

    private func writePNG(_ bitmap: NSBitmapImageRep, to path: String) {
        guard let data=bitmap.representation(using:.png,properties:[:]) else { diagnostic("render failed: PNG encoding"); return }
        do { try data.write(to:URL(fileURLWithPath:path),options:.atomic); diagnostic("rendered " + path) }
        catch { diagnostic("render failed: " + error.localizedDescription) }
    }
}
#endif
