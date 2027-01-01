#!/bin/sh
# Regenerates src/nvenc/sys.rs from the vendored nvEncodeAPI.h (NVENC API 12.1,
# from FFmpeg/nv-codec-headers tag n12.1.14.1, MIT licensed).
#
# Runs on any host with bindgen-cli and libclang. Layout is computed for
# x86_64-pc-windows-msvc. _WIN32 is undefined so the header uses its own GUID
# and RECT definitions instead of windows.h; both are layout-identical to the
# Windows types, and NVENCAPI (__stdcall) is the C ABI on x64 anyway.
set -eu
cd "$(dirname "$0")"
mkdir -p stub && : > stub/stdlib.h
bindgen nvEncodeAPI.h -o ../src/nvenc/sys.rs \
  --use-core --no-doc-comments --rust-target 1.82 \
  --default-enum-style consts --no-prepend-enum-name --with-derive-default \
  --allowlist-type 'NV_.*|_NV_.*|NVENCSTATUS|GUID|PNVENC.*' \
  --allowlist-var 'NVENCAPI_.*|NV_MAX_.*|NV_ENC_.*' \
  --blocklist-item 'NV_ENC_.*_GUID' \
  --raw-line '// Generated from nvEncodeAPI.h, Copyright (c) 2010-2023 NVIDIA Corporation, MIT licensed; the full notice is in that file.' \
  --raw-line '#![allow(non_upper_case_globals, non_camel_case_types, non_snake_case, dead_code, clippy::all)]' \
  -- -target x86_64-pc-windows-msvc -U_WIN32 -U_WIN64 -nostdinc -Istub
rm -r stub
