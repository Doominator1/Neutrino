// Neutrino's virtual display: an indirect display driver (IddCx, UMDF 2).
//
// Windows composes the display like any other and hands every finished image
// to a swap chain here. Nothing is done with it: the host captures the
// display itself. What matters is giving each image back at once, because
// DWM waits for a free one, so the thread that does it is as urgent as
// Windows lets it be, on the CPU and on the GPU.
//
// The mode a display is made for travels in its EDID, and Windows keeps
// settings (scaling, arrangement) per EDID, so each mode remembers its own.
// The usual smaller ones are there for games, and so that changing to one
// mid-session needs no new display.

#include <windows.h>
#include <avrt.h>
#include <bugcodes.h>
#include <d3d11_4.h>
#include <dxgi1_6.h>
#include <wrl/client.h>

#include <wdf.h>
#include <iddcx.h>

#include <atomic>
#include <new>
#include <thread>
#include <vector>

#include "NeutrinoVDD.h"

using Microsoft::WRL::ComPtr;

namespace {

constexpr UINT MAX_DISPLAYS = 4;
constexpr UINT MAX_CURSOR = 512;

// ---- modes

constexpr UINT EDID_SIZE = 128;
// The mode, in a descriptor of the kind EDID leaves to manufacturers.
constexpr UINT EDID_MODE = 90;
constexpr BYTE EDID_BASE[EDID_SIZE] = {
    0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00,
    0x3A, 0x92, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00,  // NTR, product 1, serial number
    0x01, 0x24, 0x01, 0x04,                          // made in 2026, EDID 1.4
    0xA5, 0x35, 0x1E, 0x78, 0x06,                    // digital, 8 bits, 53 × 30 cm, gamma 2.2, sRGB
    0xEE, 0x91, 0xA3, 0x54, 0x4C, 0x99, 0x26, 0x0F, 0x50, 0x54,
    0x00, 0x00, 0x00,
    0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01,
    // The required timing, 1920 × 1080 at 60 Hz. Windows takes the modes
    // from ParseMonitorDescription instead.
    0x02, 0x3A, 0x80, 0x18, 0x71, 0x38, 0x2D, 0x40, 0x58, 0x2C, 0x45, 0x00, 0x12, 0x2C, 0x21, 0x00, 0x00, 0x1E,
    0x00, 0x00, 0x00, 0xFC, 0x00, 'N', 'e', 'u', 't', 'r', 'i', 'n', 'o', 0x0A, 0x20, 0x20, 0x20, 0x20,
    0x00, 0x00, 0x00, 0x0F, 0x00, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0x00, 0x00, 0x00, 0x10, 0x00, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0x00, 0x00,
};
static_assert(EDID_BASE[EDID_MODE + 3] == 0x0F);

void MakeEdid(const NeutrinoVddMode& mode, BYTE (&edid)[EDID_SIZE])
{
    memcpy(edid, EDID_BASE, EDID_SIZE);
    const UINT16 packed[3] = {static_cast<UINT16>(mode.width), static_cast<UINT16>(mode.height),
                              static_cast<UINT16>(mode.hz)};
    memcpy(edid + EDID_MODE + 5, packed, sizeof(packed));
    // Windows tells monitors apart by the serial number.
    const UINT32 serial = (mode.width * 31 + mode.height) * 509 + mode.hz;
    memcpy(edid + 12, &serial, sizeof(serial));
    BYTE sum = 0;
    for (UINT i = 0; i < EDID_SIZE - 1; i++) sum += edid[i];
    edid[EDID_SIZE - 1] = static_cast<BYTE>(0 - sum);
}

bool ReadEdid(const void* data, UINT size, NeutrinoVddMode& mode)
{
    const BYTE* edid = static_cast<const BYTE*>(data);
    if (size < EDID_SIZE || memcmp(edid, EDID_BASE, 12) != 0) return false;
    UINT16 packed[3];
    memcpy(packed, edid + EDID_MODE + 5, sizeof(packed));
    mode = {packed[0], packed[1], packed[2]};
    return mode.width != 0 && mode.height != 0 && mode.hz != 0;
}

bool Valid(const NeutrinoVddMode& m)
{
    return m.width >= 320 && m.width <= 16384 && m.height >= 200 && m.height <= 16384 && m.hz >= 1 && m.hz <= 1000;
}

constexpr UINT SIZES[][2] = {{3840, 2160}, {3440, 1440}, {2560, 1600}, {2560, 1440}, {2560, 1080}, {1920, 1200},
                             {1920, 1080}, {1680, 1050}, {1600, 900},  {1440, 900},  {1280, 800},  {1280, 720}};
constexpr UINT RATES[] = {240, 144, 120, 60, 30, 24};

// Everything a display made for `own` offers, that mode first.
std::vector<NeutrinoVddMode> Modes(const NeutrinoVddMode& own)
{
    std::vector<NeutrinoVddMode> modes = {own};
    const auto add = [&](UINT width, UINT height) {
        for (const UINT hz : RATES)
            if (width != own.width || height != own.height || hz != own.hz) modes.push_back({width, height, hz});
    };
    add(own.width, own.height);
    for (const auto& size : SIZES)
        if (size[0] != own.width || size[1] != own.height) add(size[0], size[1]);
    return modes;
}

DISPLAYCONFIG_VIDEO_SIGNAL_INFO Signal(const NeutrinoVddMode& m, UINT vsyncDivider)
{
    DISPLAYCONFIG_VIDEO_SIGNAL_INFO s = {};
    s.totalSize.cx = s.activeSize.cx = m.width;
    s.totalSize.cy = s.activeSize.cy = m.height;
    s.AdditionalSignalInfo.vSyncFreqDivider = vsyncDivider;
    s.AdditionalSignalInfo.videoStandard = 255;
    s.vSyncFreq = {m.hz, 1};
    s.hSyncFreq = {m.hz * m.height, 1};
    s.scanLineOrdering = DISPLAYCONFIG_SCANLINE_ORDERING_PROGRESSIVE;
    s.pixelRate = static_cast<UINT64>(m.width) * m.height * m.hz;
    return s;
}

// ---- the images

// Takes each image Windows finishes and gives it back at once.
class ImageLoop {
public:
    ImageLoop(IDDCX_SWAPCHAIN chain, ComPtr<IDXGIDevice> device, HANDLE available)
        : m_chain(chain), m_device(std::move(device)), m_available(available),
          m_stop(CreateEventW(nullptr, TRUE, FALSE, nullptr)), m_thread([this] { Run(); })
    {
    }

    ~ImageLoop()
    {
        SetEvent(m_stop);
        m_thread.join();
        CloseHandle(m_stop);
    }

    ImageLoop(const ImageLoop&) = delete;
    ImageLoop& operator=(const ImageLoop&) = delete;

private:
    void Run()
    {
        DWORD task = 0;
        const HANDLE mmcss = AvSetMmThreadCharacteristicsW(L"Distribution", &task);
        if (mmcss) AvSetMmThreadPriority(mmcss, AVRT_PRIORITY_CRITICAL);
        TakeImages();
        // Makes Windows send a new swap chain, if it still wants one.
        WdfObjectDelete(m_chain);
        if (mmcss) AvRevertMmThreadCharacteristics(mmcss);
    }

    void TakeImages()
    {
        IDARG_IN_SWAPCHAINSETDEVICE set = {};
        set.pDevice = m_device.Get();
        if (FAILED(IddCxSwapChainSetDevice(m_chain, &set))) return;
        if (IDD_IS_FUNCTION_AVAILABLE(IddCxSetRealtimeGPUPriority)) {
            IDARG_IN_SETREALTIMEGPUPRIORITY priority = {};
            priority.pDevice = m_device.Get();
            IddCxSetRealtimeGPUPriority(m_chain, &priority);
        }
        for (;;) {
            IDARG_OUT_RELEASEANDACQUIREBUFFER image = {};
            const HRESULT hr = IddCxSwapChainReleaseAndAcquireBuffer(m_chain, &image);
            if (hr == E_PENDING) {
                const HANDLE events[] = {m_stop, m_available};
                if (WaitForMultipleObjects(ARRAYSIZE(events), events, FALSE, INFINITE) != WAIT_OBJECT_0 + 1) return;
                continue;
            }
            if (FAILED(hr)) return;
            if (image.MetaData.pSurface) image.MetaData.pSurface->Release();
            if (FAILED(IddCxSwapChainFinishedProcessingFrame(m_chain))) return;
            if (WaitForSingleObject(m_stop, 0) == WAIT_OBJECT_0) return;
        }
    }

    const IDDCX_SWAPCHAIN m_chain;
    const ComPtr<IDXGIDevice> m_device;
    const HANDLE m_available;
    const HANDLE m_stop;
    std::thread m_thread;
};

// ---- state

struct Adapter {
    IDDCX_ADAPTER adapter;
    // Which connectors have a display.
    bool used[MAX_DISPLAYS];
    WDFWAITLOCK lock;
    // Its own lock: Windows may be handing a display a swap chain while
    // another one is being unplugged.
    WDFWAITLOCK gpuLock;
    // The GPU device the swap chains use, kept while there's a display: making
    // one takes a few hundred milliseconds, and every mode change brings a
    // new swap chain.
    LUID gpu;
    ComPtr<IDXGIDevice> device;
};

struct AdapterContext { std::atomic<bool> ready; };
struct MonitorContext { Adapter* adapter; ImageLoop* images; };
struct FileContext { IDDCX_MONITOR monitor; UINT connector; };

WDF_DECLARE_CONTEXT_TYPE(Adapter);
WDF_DECLARE_CONTEXT_TYPE(AdapterContext);
WDF_DECLARE_CONTEXT_TYPE(MonitorContext);
WDF_DECLARE_CONTEXT_TYPE(FileContext);

class Locked {
public:
    explicit Locked(WDFWAITLOCK lock) : m_lock(lock) { WdfWaitLockAcquire(m_lock, nullptr); }
    ~Locked() { WdfWaitLockRelease(m_lock); }
    Locked(const Locked&) = delete;
    Locked& operator=(const Locked&) = delete;

private:
    const WDFWAITLOCK m_lock;
};

ComPtr<IDXGIDevice> DeviceOn(Adapter* a, const LUID& gpu)
{
    Locked l(a->gpuLock);
    ComPtr<ID3D11Device> known;
    if (a->device && a->gpu.LowPart == gpu.LowPart && a->gpu.HighPart == gpu.HighPart &&
        SUCCEEDED(a->device.As(&known)) && SUCCEEDED(known->GetDeviceRemovedReason()))
        return a->device;
    a->device.Reset();
    ComPtr<IDXGIFactory5> factory;
    ComPtr<IDXGIAdapter1> adapter;
    ComPtr<ID3D11Device> device;
    if (FAILED(CreateDXGIFactory2(0, IID_PPV_ARGS(&factory))) ||
        FAILED(factory->EnumAdapterByLuid(gpu, IID_PPV_ARGS(&adapter))) ||
        FAILED(D3D11CreateDevice(adapter.Get(), D3D_DRIVER_TYPE_UNKNOWN, nullptr, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                                 nullptr, 0, D3D11_SDK_VERSION, &device, nullptr, nullptr)) ||
        FAILED(device.As(&a->device)))
        return nullptr;
    a->gpu = gpu;
    return a->device;
}

// The host encodes on the NVIDIA GPU, so that's where the image has to be.
bool Nvidia(LUID& gpu)
{
    ComPtr<IDXGIFactory5> factory;
    if (FAILED(CreateDXGIFactory2(0, IID_PPV_ARGS(&factory)))) return false;
    ComPtr<IDXGIAdapter1> adapter;
    for (UINT i = 0; SUCCEEDED(factory->EnumAdapters1(i, adapter.ReleaseAndGetAddressOf())); i++) {
        DXGI_ADAPTER_DESC1 about;
        if (SUCCEEDED(adapter->GetDesc1(&about)) && about.VendorId == 0x10DE) {
            gpu = about.AdapterLuid;
            return true;
        }
    }
    return false;
}

// ---- displays

NTSTATUS Plug(Adapter* a, FileContext* file, const NeutrinoVddMode& mode, NeutrinoVddTarget& out)
{
    Locked l(a->lock);
    if (!a->adapter || !WdfObjectGet_AdapterContext(a->adapter)->ready) return STATUS_DEVICE_NOT_READY;
    if (file->monitor) return STATUS_DEVICE_BUSY;
    UINT connector = 0;
    while (connector < MAX_DISPLAYS && a->used[connector]) connector++;
    if (connector == MAX_DISPLAYS) return STATUS_TOO_MANY_NODES;

    LUID gpu;
    const bool nvidia = Nvidia(gpu);
    if (nvidia && IDD_IS_FUNCTION_AVAILABLE(IddCxAdapterSetRenderAdapter)) {
        IDARG_IN_ADAPTERSETRENDERADAPTER render = {};
        render.PreferredRenderAdapter = gpu;
        IddCxAdapterSetRenderAdapter(a->adapter, &render);
    }

    BYTE edid[EDID_SIZE];
    MakeEdid(mode, edid);
    IDDCX_MONITOR_INFO info = {};
    info.Size = sizeof(info);
    info.MonitorType = DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EXTERNAL;
    info.ConnectorIndex = connector;
    info.MonitorDescription.Size = sizeof(info.MonitorDescription);
    info.MonitorDescription.Type = IDDCX_MONITOR_DESCRIPTION_TYPE_EDID;
    info.MonitorDescription.DataSize = sizeof(edid);
    info.MonitorDescription.pData = edid;
    // The same display each time, as far as Windows is concerned: this
    // connector's.
    info.MonitorContainerId = GUID_DEVINTERFACE_NEUTRINO_VDD;
    info.MonitorContainerId.Data1 += connector + 1;

    WDF_OBJECT_ATTRIBUTES attributes;
    WDF_OBJECT_ATTRIBUTES_INIT_CONTEXT_TYPE(&attributes, MonitorContext);
    attributes.EvtCleanupCallback = [](WDFOBJECT monitor) {
        MonitorContext* m = WdfObjectGet_MonitorContext(monitor);
        delete m->images;
        m->images = nullptr;
    };
    IDARG_IN_MONITORCREATE in = {};
    in.ObjectAttributes = &attributes;
    in.pMonitorInfo = &info;
    IDARG_OUT_MONITORCREATE made = {};
    NTSTATUS status = IddCxMonitorCreate(a->adapter, &in, &made);
    if (!NT_SUCCESS(status)) return status;
    WdfObjectGet_MonitorContext(made.MonitorObject)->adapter = a;

    IDARG_OUT_MONITORARRIVAL arrived = {};
    status = IddCxMonitorArrival(made.MonitorObject, &arrived);
    if (!NT_SUCCESS(status)) {
        WdfObjectDelete(made.MonitorObject);
        return status;
    }
    a->used[connector] = true;
    file->monitor = made.MonitorObject;
    file->connector = connector;
    out.adapter = arrived.OsAdapterLuid;
    out.target = arrived.OsTargetId;
    // Ready by the time Windows has set the display up and sends a swap chain.
    if (nvidia) DeviceOn(a, gpu);
    return STATUS_SUCCESS;
}

void Unplug(Adapter* a, FileContext* file)
{
    Locked l(a->lock);
    if (!file->monitor) return;
    IddCxMonitorDeparture(file->monitor);
    file->monitor = nullptr;
    a->used[file->connector] = false;
    for (const bool used : a->used)
        if (used) return;
    // Lets the GPU sleep.
    Locked g(a->gpuLock);
    a->device.Reset();
}

// ---- what Windows asks (IddCx callbacks)

NTSTATUS AdapterReady(IDDCX_ADAPTER adapter, const IDARG_IN_ADAPTER_INIT_FINISHED* args)
{
    WdfObjectGet_AdapterContext(adapter)->ready = NT_SUCCESS(args->AdapterInitStatus);
    return STATUS_SUCCESS;
}

// The pointer stays out of the image: without this, Windows would draw it in.
NTSTATUS ModesCommitted(IDDCX_ADAPTER, const IDARG_IN_COMMITMODES* args)
{
    static const HANDLE cursorChanged = CreateEventW(nullptr, FALSE, FALSE, nullptr);
    for (UINT i = 0; i < args->PathCount; i++) {
        if (!(args->pPaths[i].Flags & IDDCX_PATH_FLAGS_ACTIVE)) continue;
        IDARG_IN_SETUP_HWCURSOR cursor = {};
        cursor.CursorInfo.Size = sizeof(cursor.CursorInfo);
        cursor.CursorInfo.ColorXorCursorSupport = IDDCX_XOR_CURSOR_SUPPORT_FULL;
        cursor.CursorInfo.AlphaCursorSupport = TRUE;
        cursor.CursorInfo.MaxX = MAX_CURSOR;
        cursor.CursorInfo.MaxY = MAX_CURSOR;
        cursor.hNewCursorDataAvailable = cursorChanged;
        // Some GPUs' limit is smaller.
        while (IddCxMonitorSetupHardwareCursor(args->pPaths[i].MonitorObject, &cursor) == STATUS_INVALID_PARAMETER &&
               cursor.CursorInfo.MaxX > 64) {
            cursor.CursorInfo.MaxX /= 2;
            cursor.CursorInfo.MaxY /= 2;
        }
    }
    return STATUS_SUCCESS;
}

NTSTATUS ParseMonitorDescription(const IDARG_IN_PARSEMONITORDESCRIPTION* in, IDARG_OUT_PARSEMONITORDESCRIPTION* out)
{
    NeutrinoVddMode mode;
    if (!ReadEdid(in->MonitorDescription.pData, in->MonitorDescription.DataSize, mode)) return STATUS_INVALID_PARAMETER;
    const auto modes = Modes(mode);
    const UINT count = static_cast<UINT>(modes.size());
    out->MonitorModeBufferOutputCount = count;
    // Asked twice: how many, then which.
    if (in->MonitorModeBufferInputCount == 0) return STATUS_SUCCESS;
    if (in->MonitorModeBufferInputCount < count) return STATUS_BUFFER_TOO_SMALL;
    for (UINT i = 0; i < count; i++) {
        IDDCX_MONITOR_MODE& m = in->pMonitorModes[i];
        m = {};
        m.Size = sizeof(m);
        m.Origin = IDDCX_MONITOR_MODE_ORIGIN_MONITORDESCRIPTOR;
        m.MonitorVideoSignalInfo = Signal(modes[i], 0);
    }
    out->PreferredMonitorModeIdx = 0;
    return STATUS_SUCCESS;
}

// Only for monitors without a description, and ours have one.
NTSTATUS DefaultModes(IDDCX_MONITOR, const IDARG_IN_GETDEFAULTDESCRIPTIONMODES*, IDARG_OUT_GETDEFAULTDESCRIPTIONMODES* out)
{
    out->DefaultMonitorModeBufferOutputCount = 0;
    out->PreferredMonitorModeIdx = NO_PREFERRED_MODE;
    return STATUS_SUCCESS;
}

NTSTATUS TargetModes(IDDCX_MONITOR, const IDARG_IN_QUERYTARGETMODES* in, IDARG_OUT_QUERYTARGETMODES* out)
{
    NeutrinoVddMode mode;
    if (!ReadEdid(in->MonitorDescription.pData, in->MonitorDescription.DataSize, mode)) return STATUS_INVALID_PARAMETER;
    const auto modes = Modes(mode);
    const UINT count = static_cast<UINT>(modes.size());
    out->TargetModeBufferOutputCount = count;
    if (in->TargetModeBufferInputCount == 0) return STATUS_SUCCESS;
    if (in->TargetModeBufferInputCount < count) return STATUS_BUFFER_TOO_SMALL;
    for (UINT i = 0; i < count; i++) {
        IDDCX_TARGET_MODE& m = in->pTargetModes[i];
        m = {};
        m.Size = sizeof(m);
        m.TargetVideoSignalInfo.targetVideoSignalInfo = Signal(modes[i], 1);
    }
    return STATUS_SUCCESS;
}

NTSTATUS AssignSwapChain(IDDCX_MONITOR monitor, const IDARG_IN_SETSWAPCHAIN* args)
{
    MonitorContext* m = WdfObjectGet_MonitorContext(monitor);
    delete m->images;
    m->images = nullptr;
    ComPtr<IDXGIDevice> device = DeviceOn(m->adapter, args->RenderAdapterLuid);
    if (device) {
        m->images = new (std::nothrow) ImageLoop(args->hSwapChain, std::move(device), args->hNextSurfaceAvailable);
    }
    // Windows tries again with a new one.
    if (!m->images) WdfObjectDelete(args->hSwapChain);
    return STATUS_SUCCESS;
}

NTSTATUS UnassignSwapChain(IDDCX_MONITOR monitor)
{
    MonitorContext* m = WdfObjectGet_MonitorContext(monitor);
    delete m->images;
    m->images = nullptr;
    return STATUS_SUCCESS;
}

void Command(WDFDEVICE device, WDFREQUEST request, size_t, size_t, ULONG code)
{
    NTSTATUS status = STATUS_INVALID_DEVICE_REQUEST;
    ULONG_PTR written = 0;
    if (code == IOCTL_NEUTRINO_VDD_ADD) {
        NeutrinoVddMode* in = nullptr;
        NeutrinoVddTarget* out = nullptr;
        status = WdfRequestRetrieveInputBuffer(request, sizeof(*in), reinterpret_cast<void**>(&in), nullptr);
        if (NT_SUCCESS(status))
            status = WdfRequestRetrieveOutputBuffer(request, sizeof(*out), reinterpret_cast<void**>(&out), nullptr);
        if (NT_SUCCESS(status)) {
            // Both buffers are the same memory.
            const NeutrinoVddMode mode = *in;
            const WDFFILEOBJECT file = WdfRequestGetFileObject(request);
            status = !Valid(mode) || !file ? STATUS_INVALID_PARAMETER
                                           : Plug(WdfObjectGet_Adapter(device), WdfObjectGet_FileContext(file), mode, *out);
            if (NT_SUCCESS(status)) written = sizeof(*out);
        }
    }
    WdfRequestCompleteWithInformation(request, status, written);
}

// ---- the device

NTSTATUS PowerUp(WDFDEVICE device, WDF_POWER_DEVICE_STATE)
{
    Adapter* a = WdfObjectGet_Adapter(device);
    if (a->adapter) return STATUS_SUCCESS;
    IDDCX_ENDPOINT_VERSION version = {};
    version.Size = sizeof(version);
    version.MajorVer = 1;
    IDDCX_ADAPTER_CAPS caps = {};
    caps.Size = sizeof(caps);
    caps.MaxMonitorsSupported = MAX_DISPLAYS;
    caps.EndPointDiagnostics.Size = sizeof(caps.EndPointDiagnostics);
    caps.EndPointDiagnostics.GammaSupport = IDDCX_FEATURE_IMPLEMENTATION_NONE;
    caps.EndPointDiagnostics.TransmissionType = IDDCX_TRANSMISSION_TYPE_WIRED_OTHER;
    caps.EndPointDiagnostics.pEndPointFriendlyName = L"Neutrino Virtual Display";
    caps.EndPointDiagnostics.pEndPointManufacturerName = L"Neutrino";
    caps.EndPointDiagnostics.pEndPointModelName = L"NeutrinoVDD";
    caps.EndPointDiagnostics.pFirmwareVersion = &version;
    caps.EndPointDiagnostics.pHardwareVersion = &version;

    WDF_OBJECT_ATTRIBUTES attributes;
    WDF_OBJECT_ATTRIBUTES_INIT_CONTEXT_TYPE(&attributes, AdapterContext);
    IDARG_IN_ADAPTER_INIT in = {};
    in.WdfDevice = device;
    in.pCaps = &caps;
    in.ObjectAttributes = &attributes;
    IDARG_OUT_ADAPTER_INIT out = {};
    const NTSTATUS status = IddCxAdapterInitAsync(&in, &out);
    if (NT_SUCCESS(status)) a->adapter = out.AdapterObject;
    return status;
}

NTSTATUS AddDevice(WDFDRIVER, PWDFDEVICE_INIT init)
{
    WDF_PNPPOWER_EVENT_CALLBACKS power;
    WDF_PNPPOWER_EVENT_CALLBACKS_INIT(&power);
    power.EvtDeviceD0Entry = PowerUp;
    WdfDeviceInitSetPnpPowerEventCallbacks(init, &power);

    WDF_FILEOBJECT_CONFIG files;
    WDF_FILEOBJECT_CONFIG_INIT(&files, nullptr, nullptr, [](WDFFILEOBJECT file) {
        Unplug(WdfObjectGet_Adapter(WdfFileObjectGetDevice(file)), WdfObjectGet_FileContext(file));
    });
    WDF_OBJECT_ATTRIBUTES fileAttributes;
    WDF_OBJECT_ATTRIBUTES_INIT_CONTEXT_TYPE(&fileAttributes, FileContext);
    WdfDeviceInitSetFileObjectConfig(init, &files, &fileAttributes);

    IDD_CX_CLIENT_CONFIG config;
    IDD_CX_CLIENT_CONFIG_INIT(&config);
    config.EvtIddCxDeviceIoControl = Command;
    config.EvtIddCxAdapterInitFinished = AdapterReady;
    config.EvtIddCxAdapterCommitModes = ModesCommitted;
    config.EvtIddCxParseMonitorDescription = ParseMonitorDescription;
    config.EvtIddCxMonitorGetDefaultDescriptionModes = DefaultModes;
    config.EvtIddCxMonitorQueryTargetModes = TargetModes;
    config.EvtIddCxMonitorAssignSwapChain = AssignSwapChain;
    config.EvtIddCxMonitorUnassignSwapChain = UnassignSwapChain;
    NTSTATUS status = IddCxDeviceInitConfig(init, &config);
    if (!NT_SUCCESS(status)) return status;

    WDF_OBJECT_ATTRIBUTES attributes;
    WDF_OBJECT_ATTRIBUTES_INIT_CONTEXT_TYPE(&attributes, Adapter);
    attributes.EvtCleanupCallback = [](WDFOBJECT device) { WdfObjectGet_Adapter(device)->~Adapter(); };
    WDFDEVICE device;
    status = WdfDeviceCreate(&init, &attributes, &device);
    if (!NT_SUCCESS(status)) return status;
    Adapter* a = new (WdfObjectGet_Adapter(device)) Adapter();

    WDF_OBJECT_ATTRIBUTES lockAttributes;
    WDF_OBJECT_ATTRIBUTES_INIT(&lockAttributes);
    lockAttributes.ParentObject = device;
    status = WdfWaitLockCreate(&lockAttributes, &a->lock);
    if (NT_SUCCESS(status)) status = WdfWaitLockCreate(&lockAttributes, &a->gpuLock);
    if (NT_SUCCESS(status)) status = WdfDeviceCreateDeviceInterface(device, &GUID_DEVINTERFACE_NEUTRINO_VDD, nullptr);
    if (NT_SUCCESS(status)) status = IddCxDeviceInitialize(device);
    return status;
}

}  // namespace

extern "C" NTSTATUS DriverEntry(PDRIVER_OBJECT driver, PUNICODE_STRING path)
{
    WDF_DRIVER_CONFIG config;
    WDF_DRIVER_CONFIG_INIT(&config, AddDevice);
    return WdfDriverCreate(driver, path, WDF_NO_OBJECT_ATTRIBUTES, &config, WDF_NO_HANDLE);
}
