// Holds AWDL (AirDrop's radio link, which takes the Wi-Fi off its channel
// again and again) down for as long as its caller stays connected. launchd
// runs it as root, one per connection, with the connection as stdin; so
// however Neutrino ends, AWDL comes back.
#include <net/if.h>
#include <poll.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <unistd.h>

static void set_awdl(int s, int up) {
    struct ifreq r;
    memset(&r, 0, sizeof r);
    strlcpy(r.ifr_name, "awdl0", sizeof r.ifr_name);
    if (ioctl(s, SIOCGIFFLAGS, &r) != 0 || !(r.ifr_flags & IFF_UP) == !up) return;
    r.ifr_flags ^= IFF_UP;
    ioctl(s, SIOCSIFFLAGS, &r);
}

int main(void) {
    int s = socket(AF_INET, SOCK_DGRAM, 0);
    struct pollfd p[2] = {{STDIN_FILENO, POLLIN, 0}, {socket(PF_ROUTE, SOCK_RAW, 0), POLLIN, 0}};
    char buf[2048];
    // macOS brings it back up now and then: down again the moment it does.
    do {
        set_awdl(s, 0);
        poll(p, 2, 1000);
        if (p[1].revents) read(p[1].fd, buf, sizeof buf);
    } while (!p[0].revents || read(STDIN_FILENO, buf, sizeof buf) > 0);
    set_awdl(s, 1);
    return 0;
}
