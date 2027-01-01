//! The display topology while streaming, set with `SetDisplayConfig`.
//!
//! The virtual display is always the primary at the client's mode. With
//! `hide_screen` it is the only active display, so the physical screens are
//! off (no signal, backlight off); otherwise every physical screen mirrors
//! it, scaled to fit. The layout is saved to Windows' display database, so
//! Windows itself keeps it when a monitor drops off and comes back, as one
//! going to sleep does: lighting that monitor up again would only send it
//! back to sleep, over and over. The entry is the one for "these monitors
//! plus the virtual display", which the user's own arrangement isn't. Once the virtual display is gone, Windows' saved layout for
//! the remaining screens is applied again: the user's own arrangement.

use crate::{clock, Error, Result};
use windows::Win32::Devices::Display::{
    DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig, SetDisplayConfig,
    DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
    DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE, DISPLAYCONFIG_PATH_INFO,
    DISPLAYCONFIG_PIXELFORMAT_32BPP, DISPLAYCONFIG_RATIONAL,
    DISPLAYCONFIG_ROTATION_IDENTITY,
    DISPLAYCONFIG_SCALING_ASPECTRATIOCENTEREDMAX, DISPLAYCONFIG_SCALING_IDENTITY,
    DISPLAYCONFIG_SCANLINE_ORDERING_PROGRESSIVE, DISPLAYCONFIG_SOURCE_DEVICE_NAME,
    DISPLAYCONFIG_TARGET_DEVICE_NAME, QDC_ALL_PATHS, QDC_ONLY_ACTIVE_PATHS,
    QUERY_DISPLAY_CONFIG_FLAGS, SDC_ALLOW_CHANGES, SDC_APPLY, SDC_TOPOLOGY_CLONE,
    SDC_SAVE_TO_DATABASE, SDC_USE_DATABASE_CURRENT, SDC_USE_SUPPLIED_DISPLAY_CONFIG,
    SET_DISPLAY_CONFIG_FLAGS,
};
use windows::Win32::Foundation::{LUID, POINTL};

const PATH_ACTIVE: u32 = 1;
const MODE_IDX_INVALID: u32 = u32::MAX;

fn wide(s: &[u16]) -> String {
    let n = s.iter().position(|&c| c == 0).unwrap_or(s.len());
    String::from_utf16_lossy(&s[..n])
}

#[derive(Clone, Copy, PartialEq, Debug)]
struct Id {
    adapter: LUID,
    id: u32,
}

fn source_of(p: &DISPLAYCONFIG_PATH_INFO) -> Id {
    Id {
        adapter: p.sourceInfo.adapterId,
        id: p.sourceInfo.id,
    }
}

fn target_of(p: &DISPLAYCONFIG_PATH_INFO) -> Id {
    Id {
        adapter: p.targetInfo.adapterId,
        id: p.targetInfo.id,
    }
}

fn query(flags: QUERY_DISPLAY_CONFIG_FLAGS) -> Result<Vec<DISPLAYCONFIG_PATH_INFO>> {
    Ok(query_with_modes(flags)?.0)
}

fn query_with_modes(
    flags: QUERY_DISPLAY_CONFIG_FLAGS,
) -> Result<(Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>)> {
    unsafe {
        loop {
            let (mut np, mut nm) = (0u32, 0u32);
            GetDisplayConfigBufferSizes(flags, &mut np, &mut nm)
                .ok()
                .map_err(|e| Error(format!("GetDisplayConfigBufferSizes: {e}")))?;
            let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
            let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
            let r = QueryDisplayConfig(
                flags,
                &mut np,
                paths.as_mut_ptr(),
                &mut nm,
                modes.as_mut_ptr(),
                None,
            );
            // ERROR_INSUFFICIENT_BUFFER: the topology changed in between.
            if r.0 == 122 {
                continue;
            }
            r.ok()
                .map_err(|e| Error(format!("QueryDisplayConfig: {e}")))?;
            paths.truncate(np as usize);
            modes.truncate(nm as usize);
            return Ok((paths, modes));
        }
    }
}

/// The monitor's device path, e.g. `\\?\DISPLAY#PSCCDD0#...UID256#{...}`.
fn monitor_path(t: Id) -> String {
    let mut n = DISPLAYCONFIG_TARGET_DEVICE_NAME::default();
    n.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME;
    n.header.size = core::mem::size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32;
    n.header.adapterId = t.adapter;
    n.header.id = t.id;
    if unsafe { DisplayConfigGetDeviceInfo(&mut n.header) } != 0 {
        return String::new();
    }
    wide(&n.monitorDevicePath).to_ascii_uppercase()
}

fn monitor_name(t: Id) -> String {
    let mut n = DISPLAYCONFIG_TARGET_DEVICE_NAME::default();
    n.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME;
    n.header.size = core::mem::size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32;
    n.header.adapterId = t.adapter;
    n.header.id = t.id;
    if unsafe { DisplayConfigGetDeviceInfo(&mut n.header) } != 0 {
        return String::new();
    }
    wide(&n.monitorFriendlyDeviceName)
}

/// The GDI name (`\\.\DISPLAYn`) of a source, which DXGI outputs report.
fn gdi_name(s: Id) -> Result<String> {
    let mut n = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
    n.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
    n.header.size = core::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
    n.header.adapterId = s.adapter;
    n.header.id = s.id;
    match unsafe { DisplayConfigGetDeviceInfo(&mut n.header) } {
        0 => Ok(wide(&n.viewGdiDeviceName)),
        e => Err(Error(format!("source name: error {e}"))),
    }
}

/// The target of one of our displays, from its monitor's path: the EDID's
/// name for it, then `UID<target>`. The path is the same in every topology;
/// the ids Windows gives a cloned display are not.
fn virtual_target(path: &str) -> Option<u32> {
    if !path.contains("NTR0001") {
        return None;
    }
    path.split('#')
        .flat_map(|part| part.split('&'))
        .find_map(|t| t.strip_prefix("UID").and_then(|n| n.parse().ok()))
}

/// Targets with a monitor connected: (target, its own number if virtual).
fn connected_targets(all: &[DISPLAYCONFIG_PATH_INFO]) -> Vec<(Id, Option<u32>)> {
    let mut out: Vec<(Id, Option<u32>)> = Vec::new();
    for p in all.iter().filter(|p| p.targetInfo.targetAvailable.as_bool()) {
        let t = target_of(p);
        if !out.iter().any(|(o, _)| *o == t) {
            out.push((t, virtual_target(&monitor_path(t))));
        }
    }
    out
}

/// The streaming layout for one virtual display.
pub struct Layout {
    pub target: u32,
    pub width: u32,
    pub height: u32,
    pub hz: u32,
    pub hide_screen: bool,
}

/// An active configuration as Windows reports it.
struct Active {
    paths: Vec<DISPLAYCONFIG_PATH_INFO>,
    modes: Vec<DISPLAYCONFIG_MODE_INFO>,
}

impl Active {
    fn query() -> Result<Self> {
        let (paths, modes) = query_with_modes(QDC_ONLY_ACTIVE_PATHS)?;
        Ok(Self { paths, modes })
    }

    fn source_size(&self, p: &DISPLAYCONFIG_PATH_INFO) -> Option<(u32, u32)> {
        let m = self
            .modes
            .get(unsafe { p.sourceInfo.Anonymous.modeInfoIdx } as usize)?;
        let s = unsafe { m.Anonymous.sourceMode };
        Some((s.width, s.height))
    }
}

/// Whether virtual display `target` is plugged in (Windows sees its target).
pub fn present(target: u32) -> Result<bool> {
    Ok(connected_targets(&query(QDC_ALL_PATHS)?).iter().any(|(_, i)| *i == Some(target)))
}

impl Layout {
    /// Waits (up to 3s) for the virtual display to appear, applies the
    /// layout and returns the GDI name of the source to capture.
    pub fn apply(&self) -> Result<String> {
        let t0 = clock::ticks();
        while !present(self.target)? {
            if clock::us(clock::ticks() - t0) > 3e6 {
                return Err(Error(format!(
                    "virtual display {} didn't appear within 3s",
                    self.target
                )));
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        // Windows turns a new display on by itself, in the saved layout if
        // there is one. Changing the topology under it only takes longer.
        let t0 = clock::ticks();
        while !self.active()? && clock::us(clock::ticks() - t0) < 500e3 {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        if !self.holds()? {
            let (paths, modes) = if self.hide_screen {
                self.alone()?
            } else {
                // Which source the screens can share is Windows' to say.
                set(None, None, SDC_APPLY | SDC_TOPOLOGY_CLONE, "topology")?;
                self.build_mirrored(&Active::query()?)?
            };
            set(
                Some(&paths),
                Some(&modes),
                SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES | SDC_SAVE_TO_DATABASE,
                "layout",
            )?;
            if !self.holds()? {
                return Err(Error(format!(
                    "Windows didn't keep the {} layout",
                    self.describe()
                )));
            }
        }
        self.name()
    }

    /// The GDI name of the source to capture. It can change with the
    /// topology.
    pub fn name(&self) -> Result<String> {
        gdi_name(source_of(self.vdd_path(&Active::query()?)?))
    }

    fn active(&self) -> Result<bool> {
        Ok(self.vdd_path(&Active::query()?).is_ok())
    }

    fn describe(&self) -> String {
        format!(
            "{}x{}@{} {}",
            self.width,
            self.height,
            self.hz,
            if self.hide_screen { "hidden" } else { "mirrored" }
        )
    }

    fn vdd_path<'a>(&self, a: &'a Active) -> Result<&'a DISPLAYCONFIG_PATH_INFO> {
        a.paths
            .iter()
            .find(|p| virtual_target(&monitor_path(target_of(p))) == Some(self.target))
            .ok_or_else(|| Error("the virtual display isn't active".into()))
    }

    /// Whether the active topology is exactly this layout. Windows changes
    /// it on its own when monitors come and go (lid, hotplug).
    pub fn holds(&self) -> Result<bool> {
        let a = Active::query()?;
        let Ok(vdd) = self.vdd_path(&a) else {
            return Ok(false);
        };
        let r = vdd.targetInfo.refreshRate;
        let hz = (r.Numerator as f64 / r.Denominator.max(1) as f64).round() as u32;
        if a.source_size(vdd) != Some((self.width, self.height)) || hz != self.hz {
            return Ok(false);
        }
        if self.hide_screen {
            return Ok(a.paths.len() == 1);
        }
        let physical: Vec<Id> = connected_targets(&query(QDC_ALL_PATHS)?)
            .into_iter()
            .filter(|(_, i)| i.is_none())
            .map(|(t, _)| t)
            .collect();
        Ok(a.paths.len() == physical.len() + 1
            && a.paths.iter().all(|p| source_of(p) == source_of(vdd))
            && physical
                .iter()
                .all(|t| a.paths.iter().any(|p| target_of(p) == *t)))
    }

    /// The virtual display as the only active one. No other screen is
    /// touched on the way there.
    fn alone(&self) -> Result<(Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>)> {
        let all = query(QDC_ALL_PATHS)?;
        let ours = |p: &&DISPLAYCONFIG_PATH_INFO| {
            p.targetInfo.targetAvailable.as_bool() && virtual_target(&monitor_path(target_of(p))) == Some(self.target)
        };
        // Its own source: one on the same adapter, the one in use if any.
        let mut path = *all
            .iter()
            .filter(ours)
            .max_by_key(|p| (source_of(p).adapter == target_of(p).adapter, p.flags & PATH_ACTIVE))
            .ok_or_else(|| Error("the virtual display has no path".into()))?;
        let source = source_of(&path);
        let mut mode = DISPLAYCONFIG_MODE_INFO {
            infoType: DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE,
            id: source.id,
            adapterId: source.adapter,
            ..Default::default()
        };
        mode.Anonymous.sourceMode.pixelFormat = DISPLAYCONFIG_PIXELFORMAT_32BPP;
        self.size(&mut mode);
        self.shape(&mut path, true);
        Ok((vec![path], vec![mode]))
    }

    /// Every screen on the virtual display's source, from the active cloned
    /// topology.
    fn build_mirrored(
        &self,
        a: &Active,
    ) -> Result<(Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>)> {
        let vdd = *self.vdd_path(a)?;
        let mut mode = *a
            .modes
            .get(unsafe { vdd.sourceInfo.Anonymous.modeInfoIdx } as usize)
            .ok_or_else(|| Error("the virtual display has no source mode".into()))?;
        self.size(&mut mode);
        let mut paths = Vec::new();
        for p in &a.paths {
            if source_of(p) != source_of(&vdd) {
                return Err(Error(format!(
                    "{} isn't cloned with the virtual display",
                    monitor_name(target_of(p))
                )));
            }
            let mut p = *p;
            let is_vdd = target_of(&p) == target_of(&vdd);
            self.shape(&mut p, is_vdd);
            paths.push(p);
        }
        Ok((paths, vec![mode]))
    }

    /// The one source mode: the client's size, as the primary.
    fn size(&self, mode: &mut DISPLAYCONFIG_MODE_INFO) {
        mode.Anonymous.sourceMode.width = self.width;
        mode.Anonymous.sourceMode.height = self.height;
        mode.Anonymous.sourceMode.position = POINTL { x: 0, y: 0 };
    }

    fn shape(&self, p: &mut DISPLAYCONFIG_PATH_INFO, is_vdd: bool) {
        p.flags = PATH_ACTIVE;
        p.sourceInfo.Anonymous.modeInfoIdx = 0;
        // Windows picks the target timing for the source mode.
        p.targetInfo.Anonymous.modeInfoIdx = MODE_IDX_INVALID;
        p.targetInfo.rotation = DISPLAYCONFIG_ROTATION_IDENTITY;
        p.targetInfo.scanLineOrdering = DISPLAYCONFIG_SCANLINE_ORDERING_PROGRESSIVE;
        if is_vdd {
            p.targetInfo.scaling = DISPLAYCONFIG_SCALING_IDENTITY;
            p.targetInfo.refreshRate = DISPLAYCONFIG_RATIONAL {
                Numerator: self.hz,
                Denominator: 1,
            };
        } else {
            p.targetInfo.scaling = DISPLAYCONFIG_SCALING_ASPECTRATIOCENTEREDMAX;
        }
    }
}

fn set(
    paths: Option<&[DISPLAYCONFIG_PATH_INFO]>,
    modes: Option<&[DISPLAYCONFIG_MODE_INFO]>,
    flags: SET_DISPLAY_CONFIG_FLAGS,
    what: &str,
) -> Result<()> {
    match unsafe { SetDisplayConfig(paths, modes, flags) } {
        0 => Ok(()),
        e => Err(Error(format!("SetDisplayConfig ({what}): error {e}"))),
    }
}

/// Whether virtual display `target`, laid out on its own (hidden), already
/// offers `w`×`h`@`hz`: then a config change can stay on it.
pub fn offers(target: u32, w: u32, h: u32, hz: u32) -> Result<bool> {
    use windows::core::PCWSTR;
    use windows::Win32::Graphics::Gdi::{EnumDisplaySettingsW, DEVMODEW, ENUM_DISPLAY_SETTINGS_MODE};
    let a = Active::query()?;
    let Some(p) = a
        .paths
        .iter()
        .find(|p| virtual_target(&monitor_path(target_of(p))) == Some(target))
    else {
        return Ok(false);
    };
    let name: Vec<u16> = gdi_name(source_of(p))?.encode_utf16().chain(Some(0)).collect();
    for i in 0.. {
        let mut dm = DEVMODEW {
            dmSize: core::mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        if !unsafe { EnumDisplaySettingsW(PCWSTR(name.as_ptr()), ENUM_DISPLAY_SETTINGS_MODE(i), &mut dm) }.as_bool() {
            return Ok(false);
        }
        if (dm.dmPelsWidth, dm.dmPelsHeight, dm.dmDisplayFrequency) == (w, h, hz) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The size of the host's own primary screen (before any virtual display),
/// rounded down to even, for clients that ask for the host's resolution.
pub fn host_size() -> Result<(u32, u32)> {
    let a = Active::query()?;
    a.paths
        .iter()
        .filter(|p| virtual_target(&monitor_path(target_of(p))).is_none())
        .find_map(|p| {
            let m = a.modes.get(unsafe { p.sourceInfo.Anonymous.modeInfoIdx } as usize)?;
            let s = unsafe { m.Anonymous.sourceMode };
            (s.position.x == 0 && s.position.y == 0).then_some((s.width & !1, s.height & !1))
        })
        .ok_or_else(|| Error("the host has no screen of its own to match; pick a resolution".into()))
}

/// Re-applies Windows' saved layout for the monitors now connected. Called
/// once the virtual display has been unplugged.
pub fn restore(target: u32) -> Result<()> {
    let t0 = clock::ticks();
    while connected_targets(&query(QDC_ALL_PATHS)?)
        .iter()
        .any(|(_, i)| *i == Some(target))
    {
        if clock::us(clock::ticks() - t0) > 3e6 {
            return Err(Error(format!(
                "virtual display {target} still present 3s after removal"
            )));
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    set(
        None,
        None,
        SDC_APPLY | SDC_USE_DATABASE_CURRENT,
        "restoring the saved layout",
    )
}
