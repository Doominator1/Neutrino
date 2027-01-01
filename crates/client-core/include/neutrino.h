// C ABI of libneutrino_client_core.a. Mirrors crates/client-core/src/lib.rs.
#pragma once
#include <stddef.h>
#include <stdint.h>

typedef struct NeutrinoClient NeutrinoClient;

// The host's congestion control sets the bitrate, up to max_mbps.
typedef struct {
    uint16_t width, height, refresh_hz;
    uint8_t hide_screen;  // 1: host's physical displays off while streaming; 0: they mirror it
    uint8_t mute_host;    // 1: host's speakers muted while streaming (the audio still streams)
    uint16_t max_mbps;    // 0: dynamic, 65535: unlimited, otherwise Mbps
    uint8_t minimize_all; // 1: minimize every host window when the session ends (once its own displays are back)
    uint8_t mic;          // 1: the client sends its microphone, which is then the host's
    uint8_t camera;       // 1: the client sends its camera, which the host then has as "Neutrino Camera"
} NeutrinoConfig;

// One access unit; valid only during the frame callback.
typedef struct {
    const uint8_t *data;  // 4-byte big-endian length-prefixed NALs, no parameter sets
    size_t len;
    const uint8_t *vps; size_t vps_len;  // set on IDR frames, else NULL
    const uint8_t *sps; size_t sps_len;
    const uint8_t *pps; size_t pps_len;
    uint32_t frame_id;
    uint8_t idr;
    uint8_t synced;  // host timestamps below are 0 until the clock is synced
    // µs on the client clock (neutrino_now_us)
    uint64_t capture_us, encode_start_us, encode_end_us;
    uint64_t rx_us;  // the frame's last chunk arrived
} NeutrinoFrame;

typedef struct {
    uint64_t frames;
    uint64_t frames_skipped;  // dropped to catch up to a newer keyframe
    uint64_t decoder_resets;  // decoder lost its state, asked for an IDR
    uint64_t resent, duplicates;  // transport repair
    int64_t rtt_us;    // -1 = unknown
    int64_t input_us;  // input event → injected on host, median µs; -1 = unknown
    int64_t picture_us;  // input event → first picture the host made after it, median µs; -1 = unknown
    uint64_t input_messages;
    uint32_t sound_ms;  // how long sound is held now to even out its arrival
} NeutrinoStats;

// kind: 1 mouse move (x, y = dx, dy device counts), 2 button (button 1..5: left,
// right, middle, X1, X2; down), 3 wheel (y vertical, x horizontal, 1/120 notches),
// 4 key (scancode: Windows set-1, 0xE0 prefix in the high byte for extended keys; down).
// 5 lock states (down: Caps Lock, button: Num Lock; each 0 or 1): the host toggles its own to match.
// 6 pointer to a place in the picture (x, y unsigned, in 1/65536ths of its width and height).
typedef struct {
    uint8_t kind, down, button, reserved;
    uint16_t scancode;
    int16_t x, y;
} NeutrinoInput;

// A gamepad's whole state, as XInput has it: button bits, triggers 0..255, sticks positive up and right.
typedef struct {
    uint16_t buttons;
    uint8_t left_trigger, right_trigger;
    int16_t left_x, left_y, right_x, right_y;
} NeutrinoPad;

enum {
    NEUTRINO_CONNECTED = 1,
    NEUTRINO_DISCONNECTED = 2,
    NEUTRINO_ERROR = 3,
    NEUTRINO_RECONFIGURED = 4,
    NEUTRINO_NOTICE = 5,  // something the host can't do; msg says what, for the user
    // An app on the host started or stopped using the microphone or camera: only send them in between.
    NEUTRINO_MIC_WANTED = 6,
    NEUTRINO_MIC_UNWANTED = 7,
    NEUTRINO_CAMERA_WANTED = 8,
    NEUTRINO_CAMERA_UNWANTED = 9,
    // Errors about the password: none was given, it's wrong, or the host asks for none while one was given.
    NEUTRINO_PASSWORD_NEEDED = 10,
    NEUTRINO_PASSWORD_WRONG = 11,
    NEUTRINO_NO_PASSWORD = 12,
};

// Returns 1 once the frame is decoded, 0 if the decoder couldn't use it (the stream then restarts from an IDR).
typedef uint8_t (*NeutrinoFrameFn)(void *ctx, const NeutrinoFrame *frame);
// Text the host put on its clipboard: UTF-8, \n line endings, valid only during the call.
typedef void (*NeutrinoClipboardFn)(void *ctx, const uint8_t *text, size_t len);
// How hard gamepad index shakes from now on: its strong and weak motor, 0 for still.
typedef void (*NeutrinoRumbleFn)(void *ctx, uint8_t index, uint8_t strong, uint8_t weak);
// A PNG the host put on its clipboard, valid only during the call.
typedef void (*NeutrinoClipboardImageFn)(void *ctx, const uint8_t *png, size_t len);
// Files and folders the host put on its clipboard: count paths of copies here, valid only during the call. They
// stay until two later copies.
typedef void (*NeutrinoClipboardFilesFn)(void *ctx, const char *const *paths, size_t count);
// What the pointer looks like: width×height premultiplied BGRA, valid only during the call.
typedef void (*NeutrinoPointerShapeFn)(void *ctx, const uint8_t *bgra, uint16_t width, uint16_t height,
                                       uint16_t hot_x, uint16_t hot_y);
// Where the pointer's hotspot is in the picture, stream pixels; visible 0 hides it. Comes from the thread that
// sent the input or a client one, never two at once.
typedef void (*NeutrinoPointerFn)(void *ctx, int32_t x, int32_t y, uint8_t visible);
// config is set for NEUTRINO_CONNECTED and NEUTRINO_RECONFIGURED: the stream the host actually sends.
typedef void (*NeutrinoEventFn)(void *ctx, int32_t kind, const NeutrinoConfig *config, const char *msg);

typedef struct {
    NeutrinoFrameFn frame;
    NeutrinoEventFn event;
    NeutrinoClipboardFn clipboard;
    NeutrinoClipboardImageFn clipboard_image;
    NeutrinoClipboardFilesFn clipboard_files;
    NeutrinoRumbleFn rumble;
    NeutrinoPointerShapeFn pointer_shape;
    NeutrinoPointerFn pointer;
    void *ctx;
} NeutrinoCallbacks;

uint64_t neutrino_now_us(void);
// width = height = 0 asks for the host's own screen size; CONNECTED reports the real one.
// Callbacks run on the client's own threads (frames on its video thread). Files the host copies are kept in
// clipboard_dir. Without a password (NULL) the connection isn't encrypted.
NeutrinoClient *neutrino_connect(const char *host, uint16_t port, const char *password, NeutrinoConfig config,
                                 const char *clipboard_dir, NeutrinoCallbacks callbacks);
// Whether the host takes password, or with NULL, takes us without one. Starts no session; blocks up to a few
// seconds. 0 if so, or the event neutrino_connect would fail with, its message in msg.
int32_t neutrino_check(const char *host, uint16_t port, const char *password, char *msg, size_t len);
void neutrino_disconnect(NeutrinoClient *client);
void neutrino_get_stats(const NeutrinoClient *client, NeutrinoStats *out);
// Any thread. Sent immediately, reliably and in order.
void neutrino_send_input(const NeutrinoClient *client, const NeutrinoInput *events, size_t count);
// Gamepad index (0..3) changed: its state, or NULL once it's gone. Any thread.
void neutrino_send_pad(const NeutrinoClient *client, uint8_t index, const NeutrinoPad *state);
// The microphone's next samples, 48 kHz mono, while NEUTRINO_MIC_WANTED holds. Never blocks.
void neutrino_send_mic(const NeutrinoClient *client, const int16_t *samples, size_t count);
// 0 while earlier camera frames are still on their way: then skip encoding this one.
uint8_t neutrino_camera_ready(const NeutrinoClient *client);
// The camera's next H.264 access unit (1280x720, Annex-B, parameter sets with every IDR), while
// NEUTRINO_CAMERA_WANTED holds. Returns 0 if it couldn't be sent: the next one must be an IDR.
uint8_t neutrino_send_camera(const NeutrinoClient *client, const uint8_t *data, size_t len);
// Key and button ups for everything held (call when releasing capture).
void neutrino_release_all(const NeutrinoClient *client);
// Changes the stream config in place: same session, no reconnect. The last frame stays up until
// the new stream's first; NEUTRINO_RECONFIGURED reports the result. Any thread, any time.
void neutrino_reconfigure(const NeutrinoClient *client, NeutrinoConfig config);
// Puts UTF-8 text (\n line endings) on the host's clipboard, delivered reliably. Any thread.
void neutrino_set_clipboard(const NeutrinoClient *client, const uint8_t *text, size_t len);
// The host's audio, 48 kHz stereo, planar: fills left and right (frames each), silence while
// buffering. For the audio output's realtime callback: never blocks.
void neutrino_audio_read(const NeutrinoClient *client, float *left, float *right, size_t frames);
// How long each side holds what the other sends to even out its arrival, ms: here the host's video and
// audio, on the host this client's camera and microphone. 0, the default, shows pictures as they come
// and holds sound for as long as it lately needed. Any thread, any time.
void neutrino_set_buffers(const NeutrinoClient *client, uint16_t client_video_ms, uint16_t client_audio_ms,
                          uint16_t host_video_ms, uint16_t host_audio_ms);
// Whether the app draws the pointer itself, from the pointer callbacks, so it moves without waiting for the
// host's picture. Off by default. Any thread, any time.
void neutrino_set_local_pointer(const NeutrinoClient *client, uint8_t on);
// One thing copied: a file or folder at path, or an open file as fd (path NULL; the client closes it) called name.
typedef struct {
    const char *path;
    const char *name;
    int32_t fd;
} NeutrinoFile;
// Puts a PNG, or files and folders, on the host's clipboard. Any thread; returns at once.
void neutrino_set_clipboard_image(const NeutrinoClient *client, const uint8_t *png, size_t len);
void neutrino_set_clipboard_files(const NeutrinoClient *client, const NeutrinoFile *files, size_t count);
