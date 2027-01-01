import AVFoundation
import AppKit
import IOKit.hid

/// What Neutrino can't do without, asked for together at launch so
/// nothing prompts mid-session.
/// - Accessibility: the event tap that takes every key (⌘Tab included) and
///   swallows it on the Mac while input is captured.
/// - Input Monitoring: raw HID mouse counts.
/// The microphone and camera are asked for when they're first turned on.
enum Permissions {
    static var accessibility: Bool { AXIsProcessTrusted() }
    static var inputMonitoring: Bool { IOHIDCheckAccess(kIOHIDRequestTypeListenEvent) == kIOHIDAccessTypeGranted }
    static var all: Bool { accessibility && inputMonitoring }

    /// Fires both system prompts at once.
    static func requestAll() {
        if !inputMonitoring { _ = IOHIDRequestAccess(kIOHIDRequestTypeListenEvent) }
        if !accessibility {
            let opts = [kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String: true] as CFDictionary
            _ = AXIsProcessTrustedWithOptions(opts)
        }
    }

    static func has(_ media: AVMediaType) -> Bool { AVCaptureDevice.authorizationStatus(for: media) == .authorized }

    /// Asks for the microphone or camera. macOS only ever asks once: after a
    /// no, its settings open instead.
    static func request(_ media: AVMediaType, then: @escaping (Bool) -> Void) {
        let asked = AVCaptureDevice.authorizationStatus(for: media) != .notDetermined
        AVCaptureDevice.requestAccess(for: media) { ok in
            DispatchQueue.main.async {
                if !ok, asked {
                    let pane = media == .audio ? "Privacy_Microphone" : "Privacy_Camera"
                    NSWorkspace.shared.open(URL(string: "x-apple.systempreferences:com.apple.preference.security?\(pane)")!)
                }
                then(ok)
            }
        }
    }
}

final class PermissionsWindow: NSObject {
    private var window: NSWindow!
    private let axStatus = NSTextField(labelWithString: "")
    private let imStatus = NSTextField(labelWithString: "")
    private var timer: Timer?
    private var onDone: (() -> Void)?

    func show(onDone: @escaping () -> Void) {
        self.onDone = onDone
        let title = NSTextField(labelWithString: "Neutrino needs two permissions")
        title.font = .boldSystemFont(ofSize: 15)
        let body = NSTextField(wrappingLabelWithString:
            "Both are asked for now, once, so nothing interrupts you while streaming. Turn Neutrino on in each list that opens.")
        body.preferredMaxLayoutWidth = 420
        let grant = NSButton(title: "Grant Permissions", target: self, action: #selector(grantPressed))
        grant.keyEquivalent = "\r"
        let axOpen = NSButton(title: "Open", target: self, action: #selector(openAccessibility))
        let imOpen = NSButton(title: "Open", target: self, action: #selector(openInputMonitoring))
        for b in [axOpen, imOpen] { b.bezelStyle = .inline }
        let grid = NSGridView(views: [
            [axStatus, NSTextField(labelWithString: "Accessibility: capture every key, including ⌘Tab"), axOpen],
            [imStatus, NSTextField(labelWithString: "Input Monitoring: read the mouse's raw counts"), imOpen],
        ])
        grid.rowSpacing = 8
        let stack = NSStackView(views: [title, body, grid, grant])
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = 14
        stack.edgeInsets = NSEdgeInsets(top: 20, left: 20, bottom: 20, right: 20)
        window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 480, height: 220),
                          styleMask: [.titled, .closable], backing: .buffered, defer: false)
        window.title = "Neutrino"
        window.contentView = stack
        window.isReleasedWhenClosed = false
        window.center()
        window.makeKeyAndOrderFront(nil)
        refresh()
        timer = Timer.scheduledTimer(withTimeInterval: 0.5, repeats: true) { [weak self] _ in self?.refresh() }
    }

    private func refresh() {
        axStatus.stringValue = Permissions.accessibility ? "✅" : "⬜️"
        imStatus.stringValue = Permissions.inputMonitoring ? "✅" : "⬜️"
        if Permissions.all {
            timer?.invalidate()
            timer = nil
            // Open what comes next before closing, or the app would quit
            // with no windows left.
            let done = onDone
            onDone = nil
            done?()
            window.close()
        }
    }

    @objc private func grantPressed() { Permissions.requestAll() }

    @objc private func openAccessibility() {
        NSWorkspace.shared.open(URL(string: "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")!)
    }

    @objc private func openInputMonitoring() {
        NSWorkspace.shared.open(URL(string: "x-apple.systempreferences:com.apple.preference.security?Privacy_ListenEvent")!)
    }
}
