import Foundation

/// Keeps AWDL (AirDrop, AirPlay and Handoff's radio link, which makes Wi-Fi
/// stutter) off for as long as this object lives.
///
/// Only root can turn it off, so a small helper (Helper/awdl.c) does, which
/// launchd starts when this connects to it. It's installed with the user's
/// password when the switch is first turned on.
final class AWDL {
    private static let label = "dev.neutrino.awdl"
    private static let helper = "/Library/PrivilegedHelperTools/\(label)"
    private static let plist = "/Library/LaunchDaemons/\(label).plist"
    private static let socketPath = "/var/run/\(label).sock"

    static var installed: Bool {
        [helper, plist].allSatisfy(FileManager.default.fileExists)
    }

    private let fd: Int32

    init?() {
        fd = socket(AF_UNIX, SOCK_STREAM, 0)
        var a = sockaddr_un()
        a.sun_family = sa_family_t(AF_UNIX)
        withUnsafeMutableBytes(of: &a.sun_path) { $0.copyBytes(from: AWDL.socketPath.utf8) }
        let ok = withUnsafePointer(to: &a) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                Darwin.connect(fd, $0, socklen_t(MemoryLayout<sockaddr_un>.size)) == 0
            }
        }
        if !ok {
            close(fd)
            return nil
        }
    }

    deinit { close(fd) }

    /// Installs the helper if it isn't yet; macOS asks for the password.
    static func install(then: @escaping (Bool) -> Void) {
        if installed { return then(true) }
        // Only this user can connect to it.
        let job: [String: Any] = [
            "Label": label,
            "ProgramArguments": [helper],
            "inetdCompatibility": ["Wait": false],
            "Sockets": ["Listener": ["SockPathName": socketPath, "SockPathMode": 0o600, "SockPathOwner": Int(getuid())]],
        ]
        guard let source = Bundle.main.path(forResource: "awdl", ofType: nil),
              let data = try? PropertyListSerialization.data(fromPropertyList: job, format: .xml, options: 0)
        else { return then(false) }
        let script = """
            on run argv
                do shell script "set -e; install -d -o root -g wheel -m 755 /Library/PrivilegedHelperTools; " & ¬
                    "install -o root -g wheel -m 755 " & quoted form of item 1 of argv & " \(helper); " & ¬
                    "printf %s " & quoted form of item 2 of argv & " > \(plist); " & ¬
                    "launchctl bootout system/\(label) 2>/dev/null || true; " & ¬
                    "launchctl bootstrap system \(plist)" ¬
                    with prompt "Neutrino needs your password once, to turn AWDL off while connected." ¬
                    with administrator privileges
            end run
            """
        let p = Process()
        p.executableURL = URL(fileURLWithPath: "/usr/bin/osascript")
        p.arguments = ["-e", script, source, String(decoding: data, as: UTF8.self)]
        p.terminationHandler = { p in DispatchQueue.main.async { then(p.terminationStatus == 0) } }
        do { try p.run() } catch { then(false) }
    }
}
