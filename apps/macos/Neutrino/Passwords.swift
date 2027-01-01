import Foundation
import Security

/// The hosts' passwords, in the login keychain.
enum Passwords {
    private static func item(_ host: HostAddress) -> [CFString: Any] {
        [kSecClass: kSecClassGenericPassword, kSecAttrService: "Neutrino", kSecAttrAccount: host.key]
    }

    static func password(for host: HostAddress) -> String? {
        var found: CFTypeRef?
        let query = item(host).merging([kSecReturnData: true]) { $1 }
        guard SecItemCopyMatching(query as CFDictionary, &found) == errSecSuccess, let data = found as? Data
        else { return nil }
        return String(decoding: data, as: UTF8.self)
    }

    static func save(_ password: String, for host: HostAddress) {
        let data = [kSecValueData: Data(password.utf8)]
        if SecItemUpdate(item(host) as CFDictionary, data as CFDictionary) == errSecItemNotFound {
            let new = item(host).merging(data) { $1 }.merging([kSecAttrLabel: "Neutrino: \(host.key)"]) { $1 }
            SecItemAdd(new as CFDictionary, nil)
        }
    }

    static func remove(for host: HostAddress) {
        SecItemDelete(item(host) as CFDictionary)
    }
}

/// What's typed as the host: an address or name, and a port if it isn't the
/// usual one.
struct HostAddress {
    static let defaultPort: UInt16 = 5160
    let host: String
    let port: UInt16

    init?(_ text: String) {
        let parts = text.split(separator: ":", omittingEmptySubsequences: false)
        guard let first = parts.first, !first.isEmpty, parts.count <= 2 else { return nil }
        host = String(first)
        guard parts.count == 2 else { port = Self.defaultPort; return }
        guard let p = UInt16(parts[1]), p > 0 else { return nil }
        port = p
    }

    var key: String { "\(host.lowercased()):\(port)" }
}
