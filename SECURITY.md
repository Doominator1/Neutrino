# Security

With a password, which is the default:
- Logging in uses OPAQUE (RFC 9807). The password is never sent, and the host doesn't store it.
- Everything after that is encrypted with AES-256-GCM, with new keys for every connection.
- Wrong passwords are limited per address.

Whoever has the password can use the PC as if sitting at it, so make it a strong one.

Without a password, nothing is encrypted and nobody is checked. The firewall then only lets in private addresses and the range VPNs like Tailscale use. Use that only on a network you trust.

Updates are downloaded from this repository's releases over HTTPS. The Mac and Android apps also check that they're signed with the same key. The Windows one isn't signed.

Neutrino hasn't had an independent security review.

To report a vulnerability, use **Report a vulnerability** in this repository's Security tab rather than a public issue.
