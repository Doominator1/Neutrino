import AppKit

/// A menu bar app. Outside a session there is only the menu bar item and
/// its panel; a session adds its window, a Dock icon and the menu bar menus
/// for as long as it runs.
///
/// Settings are the single source of truth: whatever changes them (the
/// panel, the View menu, the window entering or leaving full screen), the
/// running session is brought in line here.
@main
final class AppDelegate: NSObject, NSApplicationDelegate, NSMenuItemValidation {
    private let settings = Settings.shared
    private var menuBar: MenuBar!
    private var session: StreamController?
    /// The stream config the session was last (re)connected with.
    private var sessionConfig: NeutrinoConfig?
    /// Asking a host about its password; `check` tells the latest from any
    /// cancelled before it.
    private var checking = false
    private var check = 0
    private var logStats = false
    private var terminating = false
    private let permissions = PermissionsWindow()

    static func main() {
        let app = NSApplication.shared
        let delegate = AppDelegate()
        app.delegate = delegate
        app.setActivationPolicy(.accessory)
        app.run()
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        buildMainMenu()
        menuBar = MenuBar()
        menuBar.onConnect = { [weak self] in self?.connectPressed() }
        Updates.shared.onChange = { [weak self] in self?.menuBar.reload() }
        settings.observe { [weak self] in self?.settingsChanged() }
        if Permissions.all {
            launch()
        } else {
            NSApp.activate(ignoringOtherApps: true)
            permissions.show { [weak self] in self?.launch() }
        }
    }

    /// `--connect host[:port] [--log]` connects at launch with the saved
    /// settings; --log prints the full stats to stdout once a second.
    private func launch() {
        let args = CommandLine.arguments
        if let i = args.firstIndex(of: "--connect"), i + 1 < args.count {
            settings.host = args[i + 1]
            logStats = args.contains("--log")
            connect()
        } else {
            menuBar.show()
        }
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { false }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        if let session { session.focus() } else { menuBar.show() }
        return false
    }

    func applicationWillTerminate(_ notification: Notification) {
        terminating = true
        session?.stop()
    }

    // MARK: session

    private func connectPressed() {
        if let session {
            session.stop()
        } else if checking {
            check += 1
            checking = false
            menuBar.setState(.ended(""))
        } else {
            connect()
        }
    }

    /// With a saved password the session starts at once. Otherwise the host
    /// is asked first whether it takes what was typed, or needs a password.
    private func connect() {
        let name = settings.host
        guard let address = HostAddress(name) else {
            menuBar.note(name.isEmpty ? "Enter the host's address." : "Enter an address, or address:port.")
            return
        }
        let typed = menuBar.typedPassword
        if typed == nil, let saved = Passwords.password(for: address) {
            return start(name, address, saved)
        }
        menuBar.setState(.connecting(name))
        checking = true
        check += 1
        let this = check
        DispatchQueue.global(qos: .userInitiated).async { [self] in
            var text = [CChar](repeating: 0, count: 300)
            let kind = Int(neutrino_check(address.host, address.port, typed, &text, text.count))
            let message = String(cString: text)
            DispatchQueue.main.async { [self] in
                guard this == check else { return }
                checking = false
                switch kind {
                case 0:
                    if let typed { Passwords.save(typed, for: address) }
                    start(name, address, typed)
                case Int(NEUTRINO_PASSWORD_NEEDED), Int(NEUTRINO_PASSWORD_WRONG):
                    menuBar.setState(.locked(message, wrong: kind == Int(NEUTRINO_PASSWORD_WRONG)))
                    menuBar.show()
                default:
                    menuBar.note(message)
                }
            }
        }
    }

    private func start(_ name: String, _ address: HostAddress, _ password: String?) {
        settings.saveHost(name)
        let config = settings.streamConfig()
        let s = StreamController(name: name, address: address, password: password, config: config)
        s.logToStdout = logStats
        s.onState = { [weak self] state in self?.sessionChanged(state) }
        session = s
        sessionConfig = config
        menuBar.close()
        NSApp.setActivationPolicy(.regular)
        NSApp.activate(ignoringOtherApps: true)
        s.start()
    }

    private func sessionChanged(_ state: SessionState) {
        menuBar.setState(state)
        switch state {
        case .connecting, .streaming: return
        case let .ended(message), let .locked(message, _):
            if logStats { print("end: \(message)"); fflush(stdout) }
        }
        session = nil
        sessionConfig = nil
        guard !terminating else { return }
        NSApp.setActivationPolicy(.accessory)
        menuBar.show()
    }

    private func settingsChanged() {
        menuBar.reload()
        guard let session else { return }
        let c = settings.streamConfig()
        if let old = sessionConfig, !same(old, c) {
            sessionConfig = c
            session.reconfigure(c)
        }
        session.setFullScreen(settings.fullScreen)
        session.setVolume(settings.volume)
        session.updateBuffers()
        session.updatePointer()
        session.updateAWDL()
        session.refreshOverlay()
    }

    private func same(_ a: NeutrinoConfig, _ b: NeutrinoConfig) -> Bool {
        (a.width, a.height, a.refresh_hz) == (b.width, b.height, b.refresh_hz)
            && (a.hide_screen, a.mute_host, a.max_mbps, a.minimize_all, a.mic, a.camera)
            == (b.hide_screen, b.mute_host, b.max_mbps, b.minimize_all, b.mic, b.camera)
    }

    // MARK: menus (shown while a session runs)

    private func buildMainMenu() {
        let main = NSMenu()
        func submenu(_ title: String, _ items: [NSMenuItem]) {
            let top = NSMenuItem()
            let m = NSMenu(title: title)
            items.forEach(m.addItem)
            top.submenu = m
            main.addItem(top)
        }
        func item(_ title: String, _ action: Selector, _ key: String, _ mods: NSEvent.ModifierFlags = .command,
                  tag: Int = 0) -> NSMenuItem {
            let i = NSMenuItem(title: title, action: action, keyEquivalent: key)
            i.keyEquivalentModifierMask = mods
            i.tag = tag
            return i
        }
        submenu("Neutrino", [item("Quit Neutrino", #selector(NSApplication.terminate(_:)), "q")])
        submenu("View", [
            item("Toggle Full Screen", #selector(toggleFullScreen), "f", [.command, .control]),
            .separator(),
            item("Stats Off", #selector(setStats(_:)), "", tag: 0),
            item("Compact Stats", #selector(setStats(_:)), "", tag: 1),
            item("Full Stats", #selector(setStats(_:)), "", tag: 2),
            item("Cycle Stats", #selector(cycleStats), "o"),
            .separator(),
            item("Disconnect", #selector(disconnect), "d"),
        ])
        submenu("Window", [item("Minimize", #selector(NSWindow.performMiniaturize(_:)), "m")])
        NSApp.mainMenu = main
    }

    @objc private func toggleFullScreen() { settings.fullScreen.toggle() }
    @objc private func setStats(_ sender: NSMenuItem) { settings.stats = Settings.Stats(rawValue: sender.tag) ?? .compact }
    @objc private func cycleStats() { settings.stats = Settings.Stats(rawValue: (settings.stats.rawValue + 1) % 3) ?? .off }
    @objc private func disconnect() { session?.stop() }

    func validateMenuItem(_ item: NSMenuItem) -> Bool {
        switch item.action {
        case #selector(setStats(_:)):
            item.state = settings.stats.rawValue == item.tag ? .on : .off
        case #selector(toggleFullScreen):
            item.title = settings.fullScreen ? "Exit Full Screen" : "Enter Full Screen"
        default:
            break
        }
        return true
    }
}
