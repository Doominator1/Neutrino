// What the host and the driver say to each other. The host's side is
// crates/host/src/vdd.rs.
#pragma once

#include <initguid.h>

// {5B1D6E0A-7C43-4E0B-9B5F-3A9E7C1D20F4}
DEFINE_GUID(GUID_DEVINTERFACE_NEUTRINO_VDD, 0x5b1d6e0a, 0x7c43, 0x4e0b, 0x9b, 0x5f, 0x3a, 0x9e, 0x7c, 0x1d, 0x20, 0xf4);

// Plugs in a display made for this mode. It stays for as long as
// the handle it was asked for on is open, so it goes away with the host,
// however the host ends. One display per handle.
#define IOCTL_NEUTRINO_VDD_ADD CTL_CODE(FILE_DEVICE_UNKNOWN, 0x800, METHOD_BUFFERED, FILE_READ_ACCESS | FILE_WRITE_ACCESS)

struct NeutrinoVddMode {
    UINT32 width;
    UINT32 height;
    UINT32 hz;
};

// The display, as QueryDisplayConfig names it.
struct NeutrinoVddTarget {
    LUID adapter;
    UINT32 target;
};
