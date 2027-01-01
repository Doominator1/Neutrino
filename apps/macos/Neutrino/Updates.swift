import AppKit

/// Newer versions on GitHub: looked for once a day, installed on a click.
final class Updates {
    static let shared = Updates()
    private static let releases = URL(string: "https://github.com/Doominator1/Neutrino/releases/")!

    /// The newest version, if it's newer than this one.
    private(set) var newer: String?
    private(set) var installing = false
    var onChange: (() -> Void)?
    private var checked = Date.distantPast

    func check() {
        guard checked.timeIntervalSinceNow < -24 * 60 * 60 else { return }
        var request = URLRequest(url: Self.releases.appendingPathComponent("latest"))
        request.httpMethod = "HEAD"
        // GitHub redirects from `latest` to `tag/v1.2.3`.
        URLSession.shared.dataTask(with: request) { [self] _, response, _ in
            guard let last = response?.url?.lastPathComponent else { return }
            let current = Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String ?? ""
            DispatchQueue.main.async { [self] in
                checked = Date()
                newer = last.hasPrefix("v") && Self.isNewer(String(last.dropFirst()), than: current)
                    ? String(last.dropFirst()) : nil
                onChange?()
            }
        }.resume()
    }

    /// Puts the new version in this one's place and opens it. Says why if it can't.
    func install(failed: @escaping (String) -> Void) {
        guard let version = newer, !installing else { return }
        installing = true
        onChange?()
        let zip = Self.releases.appendingPathComponent("download/v\(version)/Neutrino-macOS.zip")
        URLSession.shared.downloadTask(with: zip) { [self] file, response, error in
            var problem: String?
            do {
                guard let file, (response as? HTTPURLResponse)?.statusCode == 200 else {
                    throw Problem(error?.localizedDescription ?? "The download failed.")
                }
                try replace(with: file)
            } catch {
                problem = (error as? Problem)?.text ?? error.localizedDescription
            }
            DispatchQueue.main.async { [self] in
                installing = false
                onChange?()
                if let problem { failed("Couldn't update. \(problem)") } else { reopen(failed) }
            }
        }.resume()
    }

    private struct Problem: Error {
        let text: String
        init(_ text: String) { self.text = text }
    }

    private func replace(with zip: URL) throws {
        let app = Bundle.main.bundleURL
        // macOS runs a downloaded app that was never moved from a read-only copy.
        guard !app.path.contains("/AppTranslocation/") else {
            throw Problem("Move Neutrino to Applications first.")
        }
        let files = FileManager.default
        let folder = try files.url(for: .itemReplacementDirectory, in: .userDomainMask, appropriateFor: app, create: true)
        defer { try? files.removeItem(at: folder) }
        let unzip = Process()
        unzip.executableURL = URL(fileURLWithPath: "/usr/bin/ditto")
        unzip.arguments = ["-x", "-k", zip.path, folder.path]
        try unzip.run()
        unzip.waitUntilExit()
        let new = folder.appendingPathComponent("Neutrino.app")
        guard Self.sameSigner(new) else { throw Problem("The download isn't signed like this app.") }
        _ = try files.replaceItemAt(app, withItemAt: new)
    }

    /// Whether it meets this app's own signing requirement, which macOS also
    /// ties the permissions to.
    private static func sameSigner(_ app: URL) -> Bool {
        var me: SecCode?, mine: SecStaticCode?, its: SecStaticCode?, requirement: SecRequirement?
        guard SecCodeCopySelf([], &me) == errSecSuccess, let me,
              SecCodeCopyStaticCode(me, [], &mine) == errSecSuccess, let mine,
              SecCodeCopyDesignatedRequirement(mine, [], &requirement) == errSecSuccess, let requirement,
              SecStaticCodeCreateWithPath(app as CFURL, [], &its) == errSecSuccess, let its
        else { return false }
        return SecStaticCodeCheckValidity(its, SecCSFlags(rawValue: kSecCSCheckAllArchitectures), requirement) == errSecSuccess
    }

    /// This one only quits once the new one is open.
    private func reopen(_ failed: @escaping (String) -> Void) {
        let new = NSWorkspace.OpenConfiguration()
        new.createsNewApplicationInstance = true
        NSWorkspace.shared.openApplication(at: Bundle.main.bundleURL, configuration: new) { _, error in
            DispatchQueue.main.async {
                if error == nil { NSApp.terminate(nil) } else { failed("Updated. Quit Neutrino and open it again.") }
            }
        }
    }

    private static func isNewer(_ a: String, than b: String) -> Bool {
        func parts(_ v: String) -> [Int] {
            let n = v.split(separator: ".").map { Int($0) }
            return n.contains(nil) ? [] : n.compactMap { $0 }
        }
        return parts(b).lexicographicallyPrecedes(parts(a))
    }
}
