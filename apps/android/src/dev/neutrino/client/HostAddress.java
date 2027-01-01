package dev.neutrino.client;

import java.util.Locale;

/** What's typed as the host: an address or name, and a port if it isn't the usual one. */
final class HostAddress {
    static final int DEFAULT_PORT = 5160;
    final String host;
    final int port;

    private HostAddress(String host, int port) {
        this.host = host;
        this.port = port;
    }

    /** Null if it's neither. */
    static HostAddress parse(String text) {
        String[] parts = text.split(":", -1);
        if (parts[0].isEmpty() || parts.length > 2) return null;
        if (parts.length == 1) return new HostAddress(parts[0], DEFAULT_PORT);
        try {
            int port = Integer.parseInt(parts[1]);
            return port > 0 && port < 65536 ? new HostAddress(parts[0], port) : null;
        } catch (NumberFormatException e) {
            return null;
        }
    }

    String key() { return host.toLowerCase(Locale.ROOT) + ":" + port; }
}
