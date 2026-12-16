//! The Virtual Display Driver's monitor, driven through the Windows display configuration
//! (ADR-0021).
//!
//! The driver plugs its monitor in when its device starts and has no working way to unplug it:
//! `<count>0</count>` is read as 1, and every pipe command that reloads the driver crashes its
//! host process. So the monitor stays plugged in, and "create" and "remove" put it on the
//! desktop and take it off, as Win+P does. No administrator rights, pipe or settings file.

use crate::{Error, Mode, Monitor, VirtualDisplay};
use std::time::{Duration, Instant};
use windows::Win32::Devices::Display::{
    DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
    DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_MODE_INFO_0,
    DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_PIXELFORMAT_32BPP,
    DISPLAYCONFIG_RATIONAL, DISPLAYCONFIG_SCANLINE_ORDERING_PROGRESSIVE,
    DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_SOURCE_MODE, DISPLAYCONFIG_TARGET_DEVICE_NAME,
    DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS,
    QueryDisplayConfig, SDC_ALLOW_CHANGES, SDC_APPLY, SDC_SAVE_TO_DATABASE, SDC_TOPOLOGY_EXTEND,
    SDC_USE_SUPPLIED_DISPLAY_CONFIG, SetDisplayConfig,
};
use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, LUID, POINTL};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
use windows::Win32::Graphics::Gdi::{
    DEVMODEW, DISPLAY_DEVICEW, ENUM_CURRENT_SETTINGS, ENUM_DISPLAY_SETTINGS_MODE,
    EnumDisplayDevicesW, EnumDisplaySettingsW,
};
use windows::core::PCWSTR;

/// Hardware id in the driver's `MttVDD.inf`.
const HARDWARE_ID: &str = r"Root\MttVDD";
/// Manufacturer and product of the EDID built into the driver (bytes 8..12: 36 94 37 13).
const EDID: (u16, u16) = (0x9436, 0x1337);
/// `DISPLAYCONFIG_PATH_MODE_IDX_INVALID`: Windows picks the mode (from the refresh rate).
const NO_MODE: u32 = u32::MAX;
/// How long Windows may take to show a change that it already reported as done.
const SETTLE: Duration = Duration::from_secs(2);

fn text(s: &[u16]) -> String {
    let end = s.iter().position(|&c| c == 0).unwrap_or(s.len());
    String::from_utf16_lossy(&s[..end])
}

/// Polls `f` until it yields a value, for at most [`SETTLE`].
fn settle<T>(mut f: impl FnMut() -> Result<Option<T>, Error>) -> Result<Option<T>, Error> {
    let deadline = Instant::now() + SETTLE;
    loop {
        if let Some(v) = f()? {
            return Ok(Some(v));
        }
        if Instant::now() >= deadline {
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The driver's display device.
struct Device([u16; 32]);

impl Device {
    fn find() -> Option<Self> {
        for i in 0.. {
            let mut d = DISPLAY_DEVICEW {
                cb: size_of::<DISPLAY_DEVICEW>() as u32,
                ..Default::default()
            };
            // SAFETY: `d` is a live struct with its size set; a null device lists the adapters.
            if !unsafe { EnumDisplayDevicesW(PCWSTR::null(), i, &mut d, 0) }.as_bool() {
                break;
            }
            if text(&d.DeviceID).eq_ignore_ascii_case(HARDWARE_ID) {
                return Some(Self(d.DeviceName));
            }
        }
        None
    }

    fn mode(&self, which: ENUM_DISPLAY_SETTINGS_MODE) -> Option<Mode> {
        let mut m = DEVMODEW {
            dmSize: size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        // SAFETY: the name is NUL-terminated (Windows wrote it) and `m` has its size set.
        unsafe { EnumDisplaySettingsW(PCWSTR(self.0.as_ptr()), which, &mut m) }
            .as_bool()
            .then_some(Mode {
                width: m.dmPelsWidth,
                height: m.dmPelsHeight,
                refresh_hz: m.dmDisplayFrequency,
            })
    }

    /// The driver's mode list; it can be read while the monitor is off the desktop.
    fn modes(&self) -> Vec<Mode> {
        let mut modes: Vec<Mode> = (0..)
            .map_while(|i| self.mode(ENUM_DISPLAY_SETTINGS_MODE(i)))
            .collect();
        modes.sort_unstable();
        modes.dedup();
        modes
    }

    fn current(&self) -> Option<Mode> {
        self.mode(ENUM_CURRENT_SETTINGS)
    }
}

/// The active display layout: which source (desktop rectangle) feeds which target (monitor).
#[derive(Clone)]
pub struct Layout {
    paths: Vec<DISPLAYCONFIG_PATH_INFO>,
    modes: Vec<DISPLAYCONFIG_MODE_INFO>,
}

fn source_idx(p: &DISPLAYCONFIG_PATH_INFO) -> u32 {
    // SAFETY: both union members are plain 32-bit data; queried without the virtual-mode flag,
    // the field is an index.
    unsafe { p.sourceInfo.Anonymous.modeInfoIdx }
}

fn target_idx(p: &DISPLAYCONFIG_PATH_INFO) -> u32 {
    // SAFETY: as in `source_idx`.
    unsafe { p.targetInfo.Anonymous.modeInfoIdx }
}

fn source_key(p: &DISPLAYCONFIG_PATH_INFO) -> (LUID, u32) {
    (p.sourceInfo.adapterId, p.sourceInfo.id)
}

fn as_source(m: &DISPLAYCONFIG_MODE_INFO) -> Option<DISPLAYCONFIG_SOURCE_MODE> {
    if m.infoType != DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE {
        return None;
    }
    // SAFETY: `infoType` says this union member is the valid one.
    Some(unsafe { m.Anonymous.sourceMode })
}

fn overlap(a: &DISPLAYCONFIG_SOURCE_MODE, b: &DISPLAYCONFIG_SOURCE_MODE) -> bool {
    let apart = |p: i32, len: u32, q: i32| i64::from(p) + i64::from(len) <= i64::from(q);
    !(apart(a.position.x, a.width, b.position.x)
        || apart(b.position.x, b.width, a.position.x)
        || apart(a.position.y, a.height, b.position.y)
        || apart(b.position.y, b.height, a.position.y))
}

impl Layout {
    /// Reads the active layout (changes nothing).
    pub fn active() -> Result<Self, Error> {
        // The sizes can change between the two calls.
        for _ in 0..5 {
            let (mut np, mut nm) = (0, 0);
            // SAFETY: out-pointers to locals.
            let e = unsafe { GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm) };
            if e != ERROR_SUCCESS {
                return Err(Error::Os(format!("GetDisplayConfigBufferSizes: {}", e.0)));
            }
            let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
            let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
            // SAFETY: the arrays hold the `np` and `nm` elements the call is told about.
            let e = unsafe {
                QueryDisplayConfig(
                    QDC_ONLY_ACTIVE_PATHS,
                    &mut np,
                    paths.as_mut_ptr(),
                    &mut nm,
                    modes.as_mut_ptr(),
                    None,
                )
            };
            if e == ERROR_INSUFFICIENT_BUFFER {
                continue;
            }
            if e != ERROR_SUCCESS {
                return Err(Error::Os(format!("QueryDisplayConfig: {}", e.0)));
            }
            paths.truncate(np as usize);
            modes.truncate(nm as usize);
            return Ok(Self { paths, modes });
        }
        Err(Error::Os("the display layout keeps changing".into()))
    }

    /// Makes this the active layout, and the one Windows remembers for these monitors.
    pub fn apply(&self) -> Result<(), Error> {
        set(
            Some((&self.paths, &self.modes)),
            SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_SAVE_TO_DATABASE | SDC_ALLOW_CHANGES,
        )
    }

    /// One line per active monitor, for logs and the spike tool.
    pub fn describe(&self) -> Vec<String> {
        self.paths
            .iter()
            .map(|p| {
                let r = p.targetInfo.refreshRate;
                let at = self.source(p).map_or("?".into(), |s| {
                    format!(
                        "{}x{} at ({}, {})",
                        s.width, s.height, s.position.x, s.position.y
                    )
                });
                format!(
                    "{}{} source {} target {}: {at}, {:.2} Hz",
                    source_name(p),
                    if is_vdd(p) { " (virtual)" } else { "" },
                    p.sourceInfo.id,
                    p.targetInfo.id,
                    f64::from(r.Numerator) / f64::from(r.Denominator.max(1)),
                )
            })
            .collect()
    }

    fn source(&self, p: &DISPLAYCONFIG_PATH_INFO) -> Option<DISPLAYCONFIG_SOURCE_MODE> {
        self.modes.get(source_idx(p) as usize).and_then(as_source)
    }

    /// The path with `is_vdd`'s monitor, if that monitor is on.
    fn find(&self, is_vdd: impl Fn(&DISPLAYCONFIG_PATH_INFO) -> bool) -> Option<usize> {
        self.paths.iter().position(is_vdd)
    }

    /// Whether path `i` shows its own desktop area, not a copy of another monitor's.
    fn extended(&self, i: usize) -> bool {
        let key = source_key(&self.paths[i]);
        self.paths.iter().filter(|p| source_key(p) == key).count() == 1
    }

    /// The layout without path `i`, keeping only the modes still in use. If the primary (the
    /// source at the origin) goes, the first remaining source takes its place.
    fn without(&self, i: usize) -> Self {
        let mut out = Self {
            paths: self.paths.clone(),
            modes: Vec::new(),
        };
        out.paths.remove(i);
        let mut moved = vec![None; self.modes.len()];
        for p in &mut out.paths {
            let (s, t) = (source_idx(p), target_idx(p));
            let mut keep = |old: u32| match moved.get_mut(old as usize) {
                Some(new) => *new.get_or_insert_with(|| {
                    out.modes.push(self.modes[old as usize]);
                    out.modes.len() as u32 - 1
                }),
                None => NO_MODE,
            };
            p.sourceInfo.Anonymous.modeInfoIdx = keep(s);
            p.targetInfo.Anonymous.modeInfoIdx = keep(t);
        }
        out.shift_to_origin(None);
        out
    }

    /// Moves every source so that `primary`, or else the first source, is at the origin. With
    /// no `primary` a layout that already has a source there stays as it is.
    fn shift_to_origin(&mut self, primary: Option<POINTL>) {
        let sources: Vec<_> = self.modes.iter().filter_map(as_source).collect();
        let origin = POINTL { x: 0, y: 0 };
        if primary.is_none() && sources.iter().any(|s| s.position == origin) {
            return;
        }
        let Some(by) = primary.or(sources.first().map(|s| s.position)) else {
            return;
        };
        for m in &mut self.modes {
            if let Some(mut s) = as_source(m) {
                s.position.x -= by.x;
                s.position.y -= by.y;
                m.Anonymous = DISPLAYCONFIG_MODE_INFO_0 { sourceMode: s };
            }
        }
    }

    /// This layout (without the virtual monitor) plus the virtual monitor's `path` in `mode`.
    /// `was` is its current rectangle: kept when the size stays and it overlaps nothing, else
    /// the monitor goes to the right of the others.
    fn with(
        &self,
        mut path: DISPLAYCONFIG_PATH_INFO,
        was: Option<DISPLAYCONFIG_SOURCE_MODE>,
        mode: Mode,
    ) -> Result<Self, Error> {
        if self
            .paths
            .iter()
            .any(|p| source_key(p) == source_key(&path))
        {
            return Err(Error::Os(
                "the virtual monitor shares its source with another monitor".into(),
            ));
        }
        let others: Vec<_> = self.modes.iter().filter_map(as_source).collect();
        let right = others
            .iter()
            .max_by_key(|s| i64::from(s.position.x) + i64::from(s.width))
            .map_or(POINTL { x: 0, y: 0 }, |s| POINTL {
                x: s.position.x.saturating_add_unsigned(s.width),
                y: s.position.y,
            });
        let mut source = DISPLAYCONFIG_SOURCE_MODE {
            width: mode.width,
            height: mode.height,
            pixelFormat: DISPLAYCONFIG_PIXELFORMAT_32BPP,
            position: right,
        };
        if let Some(w) = was
            && (w.width, w.height) == (mode.width, mode.height)
            && !others.iter().any(|o| overlap(o, &w))
        {
            source.position = w.position;
        }
        let mut out = self.clone();
        out.modes.push(DISPLAYCONFIG_MODE_INFO {
            infoType: DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE,
            id: path.sourceInfo.id,
            adapterId: path.sourceInfo.adapterId,
            Anonymous: DISPLAYCONFIG_MODE_INFO_0 { sourceMode: source },
        });
        path.sourceInfo.Anonymous.modeInfoIdx = out.modes.len() as u32 - 1;
        // No target mode: Windows builds it from the refresh rate.
        path.targetInfo.Anonymous.modeInfoIdx = NO_MODE;
        path.targetInfo.refreshRate = DISPLAYCONFIG_RATIONAL {
            Numerator: mode.refresh_hz,
            Denominator: 1,
        };
        path.targetInfo.scanLineOrdering = DISPLAYCONFIG_SCANLINE_ORDERING_PROGRESSIVE;
        out.paths.push(path);
        Ok(out)
    }

    /// This layout with the virtual monitor as the primary one (the spike's R10 run only).
    pub fn with_vdd_primary(&self) -> Option<Self> {
        let i = self.find(is_vdd).filter(|&i| self.extended(i))?;
        let at = self.source(&self.paths[i])?.position;
        let mut out = self.clone();
        out.shift_to_origin(Some(at));
        Some(out)
    }
}

fn set(
    layout: Option<(&[DISPLAYCONFIG_PATH_INFO], &[DISPLAYCONFIG_MODE_INFO])>,
    flags: windows::Win32::Devices::Display::SET_DISPLAY_CONFIG_FLAGS,
) -> Result<(), Error> {
    // SAFETY: the slices outlive the call, which only reads them.
    match unsafe { SetDisplayConfig(layout.map(|l| l.0), layout.map(|l| l.1), SDC_APPLY | flags) } {
        0 => Ok(()),
        5 => Err(Error::Os(
            "SetDisplayConfig: access denied (not running in the user's desktop session)".into(),
        )),
        e => Err(Error::Os(format!("SetDisplayConfig: error {e}"))),
    }
}

fn is_vdd(p: &DISPLAYCONFIG_PATH_INFO) -> bool {
    let mut name = DISPLAYCONFIG_TARGET_DEVICE_NAME {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
            size: size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32,
            adapterId: p.targetInfo.adapterId,
            id: p.targetInfo.id,
        },
        ..Default::default()
    };
    // SAFETY: the header is the first field of a live struct whose full size it states.
    let e = unsafe { DisplayConfigGetDeviceInfo((&raw mut name).cast()) };
    e == 0 && (name.edidManufactureId, name.edidProductCodeId) == EDID
}

/// The GDI name (`\\.\DISPLAY1`) of the path's source; empty if Windows does not know it.
fn source_name(p: &DISPLAYCONFIG_PATH_INFO) -> String {
    let mut name = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
            size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
            adapterId: p.sourceInfo.adapterId,
            id: p.sourceInfo.id,
        },
        ..Default::default()
    };
    // SAFETY: as in `is_vdd`.
    match unsafe { DisplayConfigGetDeviceInfo((&raw mut name).cast()) } {
        0 => text(&name.viewGdiDeviceName),
        _ => String::new(),
    }
}

/// The LUID of the adapter whose DXGI output is `name`: the GPU that renders that monitor, and
/// the one Desktop Duplication and the encoder must use.
fn render_adapter(name: &str) -> Result<Option<u64>, Error> {
    let os = |e: windows::core::Error| Error::Os(format!("DXGI: {e}"));
    // A new factory each time: an old one does not see display changes.
    // SAFETY: plain factory creation.
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }.map_err(os)?;
    for a in 0.. {
        // SAFETY: enumeration ends with DXGI_ERROR_NOT_FOUND.
        let Ok(adapter) = (unsafe { factory.EnumAdapters1(a) }) else {
            break;
        };
        for o in 0.. {
            // SAFETY: as above, on a live adapter.
            let Ok(output) = (unsafe { adapter.EnumOutputs(o) }) else {
                break;
            };
            // SAFETY: a live output.
            let desc = unsafe { output.GetDesc() }.map_err(os)?;
            if text(&desc.DeviceName) == name {
                // SAFETY: a live adapter.
                let luid = unsafe { adapter.GetDesc1() }.map_err(os)?.AdapterLuid;
                return Ok(Some(
                    u64::from(luid.HighPart as u32) << 32 | u64::from(luid.LowPart),
                ));
            }
        }
    }
    Ok(None)
}

/// The installed driver's monitor.
pub struct Vdd(());

impl Vdd {
    /// `Err(DriverMissing)` without an enabled driver device.
    pub fn detect() -> Result<Self, Error> {
        Device::find().map(|_| Self(())).ok_or(Error::DriverMissing)
    }

    /// The modes the driver offers (read-only).
    pub fn modes(&self) -> Result<Vec<Mode>, Error> {
        Ok(Device::find().ok_or(Error::DriverMissing)?.modes())
    }
}

fn attach(before: &Layout, device: &Device, mode: Mode) -> Result<(), Error> {
    let vdd = before.find(is_vdd);
    let others = vdd.map_or_else(|| before.clone(), |i| before.without(i));
    let (path, was) = match vdd.filter(|&i| before.extended(i)) {
        Some(i) => (before.paths[i], before.source(&before.paths[i])),
        None => {
            // Off, or a copy of another monitor. Only Windows knows which source it can drive:
            // extend the desktop onto it and read that back.
            set(None, SDC_TOPOLOGY_EXTEND)?;
            settle(|| {
                let l = Layout::active()?;
                Ok(l.find(is_vdd)
                    .filter(|&i| l.extended(i))
                    .map(|i| (l.paths[i], l.source(&l.paths[i]))))
            })?
            .ok_or_else(|| Error::Os("Windows did not extend onto the virtual monitor".into()))?
        }
    };
    // `others` also undoes what the extend did to the owner's real monitors.
    others.with(path, was, mode)?.apply()?;
    settle(|| Ok((device.current() == Some(mode)).then_some(())))?.ok_or_else(|| {
        let got = device.current().map_or("off".into(), |m| m.to_string());
        Error::Os(format!("the virtual monitor is {got}, wanted {mode}"))
    })
}

impl VirtualDisplay for Vdd {
    fn create(&mut self, mode: Mode) -> Result<Monitor, Error> {
        let device = Device::find().ok_or(Error::DriverMissing)?;
        let offered = device.modes();
        if !offered.contains(&mode) {
            return Err(Error::ModeNotOffered {
                wanted: mode,
                offered,
            });
        }
        let before = Layout::active()?;
        let ready = before.find(is_vdd).is_some_and(|i| before.extended(i))
            && device.current() == Some(mode);
        let name = text(&device.0);
        let adapter = if ready {
            Ok(())
        } else {
            attach(&before, &device, mode)
        }
        .and_then(|()| {
            settle(|| render_adapter(&name))?
                .ok_or_else(|| Error::Os(format!("no DXGI output is {name}")))
        });
        match adapter {
            Ok(adapter_luid) => Ok(Monitor { name, adapter_luid }),
            Err(e) if ready => Err(e),
            Err(e) => Err(match before.apply() {
                Ok(()) => e,
                Err(r) => Error::Os(format!("{e}; the previous layout was not restored: {r}")),
            }),
        }
    }

    fn remove(&mut self) -> Result<(), Error> {
        let active = Layout::active()?;
        let Some(i) = active.find(is_vdd) else {
            return Ok(());
        };
        let others = active.without(i);
        if others.paths.is_empty() {
            return Err(Error::OnlyDisplay);
        }
        others.apply()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VDD: u32 = 100;
    const M60: Mode = Mode {
        width: 2960,
        height: 1848,
        refresh_hz: 60,
    };

    /// `(target id, source id, x, y, width, height)`; paths with the same source id share its
    /// mode, as Windows returns a duplicated screen. Target modes come first, so every index
    /// moves when a path goes.
    fn layout(monitors: &[(u32, u32, i32, i32, u32, u32)]) -> Layout {
        let mut l = Layout {
            paths: Vec::new(),
            modes: Vec::new(),
        };
        for &(target, source, x, y, width, height) in monitors {
            let mut p = DISPLAYCONFIG_PATH_INFO::default();
            p.targetInfo.id = target;
            p.sourceInfo.id = source;
            p.targetInfo.Anonymous.modeInfoIdx = l.modes.len() as u32;
            l.modes.push(DISPLAYCONFIG_MODE_INFO {
                id: target,
                ..Default::default()
            });
            let shared = l.paths.iter().find(|q| q.sourceInfo.id == source);
            p.sourceInfo.Anonymous.modeInfoIdx = match shared {
                Some(q) => source_idx(q),
                None => {
                    l.modes.push(DISPLAYCONFIG_MODE_INFO {
                        infoType: DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE,
                        id: source,
                        Anonymous: DISPLAYCONFIG_MODE_INFO_0 {
                            sourceMode: DISPLAYCONFIG_SOURCE_MODE {
                                width,
                                height,
                                pixelFormat: DISPLAYCONFIG_PIXELFORMAT_32BPP,
                                position: POINTL { x, y },
                            },
                        },
                        ..Default::default()
                    });
                    l.modes.len() as u32 - 1
                }
            };
            l.paths.push(p);
        }
        l
    }

    /// Back to the tuples, checking that every index points at its own monitor's mode.
    fn monitors(l: &Layout) -> Vec<(u32, u32, i32, i32, u32, u32)> {
        l.paths
            .iter()
            .map(|p| {
                let t = target_idx(p);
                if t != NO_MODE {
                    assert_eq!(l.modes[t as usize].id, p.targetInfo.id);
                }
                assert_eq!(l.modes[source_idx(p) as usize].id, p.sourceInfo.id);
                let s = l.source(p).expect("a source mode");
                (
                    p.targetInfo.id,
                    p.sourceInfo.id,
                    s.position.x,
                    s.position.y,
                    s.width,
                    s.height,
                )
            })
            .collect()
    }

    fn vdd(p: &DISPLAYCONFIG_PATH_INFO) -> bool {
        p.targetInfo.id == VDD
    }

    const PANEL: (u32, u32, i32, i32, u32, u32) = (1, 0, 0, 0, 1920, 1080);

    #[test]
    fn removing_an_extended_monitor_keeps_the_others_as_they_were() {
        let l = layout(&[
            (VDD, 4, 1920, 0, 2960, 1848),
            PANEL,
            (2, 1, -800, 0, 800, 600),
        ]);
        let i = l.find(vdd).unwrap();
        assert!(l.extended(i));
        let out = l.without(i);
        assert_eq!(monitors(&out), [PANEL, (2, 1, -800, 0, 800, 600)]);
        assert_eq!(out.modes.len(), 4, "the virtual monitor's modes are gone");
    }

    #[test]
    fn removing_a_duplicate_keeps_the_shared_source() {
        let l = layout(&[PANEL, (VDD, 0, 0, 0, 1920, 1080)]);
        let i = l.find(vdd).unwrap();
        assert!(!l.extended(i), "a copy of the panel is not its own screen");
        let out = l.without(i);
        assert_eq!(monitors(&out), [PANEL]);
        assert_eq!(out.modes.len(), 2);
    }

    #[test]
    fn removing_the_primary_hands_the_origin_to_the_next_monitor() {
        let l = layout(&[
            (VDD, 4, 0, 0, 2960, 1848),
            (1, 0, -1920, 10, 1920, 1080),
            (2, 1, -2720, 10, 800, 600),
        ]);
        assert_eq!(monitors(&l.without(0)), [PANEL, (2, 1, -800, 0, 800, 600)]);
    }

    #[test]
    fn removing_the_only_monitor_leaves_nothing() {
        let l = layout(&[(VDD, 4, 0, 0, 2960, 1848)]).without(0);
        assert!(l.paths.is_empty() && l.modes.is_empty());
    }

    #[test]
    fn a_new_monitor_goes_right_of_the_others_with_the_wanted_mode() {
        let l = layout(&[PANEL, (2, 1, 1920, 200, 800, 600)]);
        let path = layout(&[(VDD, 4, 0, 0, 1, 1)]).paths[0];
        let out = l.with(path, None, M60).unwrap();
        assert_eq!(monitors(&out)[2], (VDD, 4, 2720, 200, 2960, 1848));
        let p = out.paths[2];
        assert_eq!(target_idx(&p), NO_MODE);
        let r = p.targetInfo.refreshRate;
        assert_eq!((r.Numerator, r.Denominator), (60, 1));
        assert_eq!(monitors(&out)[..2], monitors(&l)[..], "the others stay");
    }

    #[test]
    fn the_owners_position_is_kept_unless_the_size_changed_or_it_overlaps() {
        let l = layout(&[PANEL]);
        let x_of = |x, w, h| {
            let one = layout(&[(VDD, 4, x, 0, w, h)]);
            let out = l
                .with(one.paths[0], one.source(&one.paths[0]), M60)
                .unwrap();
            monitors(&out)[1].2
        };
        assert_eq!(x_of(-2960, 2960, 1848), -2960, "left of the panel: kept");
        assert_eq!(x_of(-1920, 1920, 1080), 1920, "another size");
        assert_eq!(x_of(0, 2960, 1848), 1920, "on top of the panel");
    }

    #[test]
    fn a_source_shared_with_another_monitor_is_refused() {
        let path = layout(&[(VDD, 0, 0, 0, 1, 1)]).paths[0];
        assert!(layout(&[PANEL]).with(path, None, M60).is_err());
    }

    #[test]
    fn moving_the_origin_moves_every_source() {
        let mut l = layout(&[PANEL, (VDD, 4, 1920, 0, 2960, 1848)]);
        l.shift_to_origin(Some(POINTL { x: 1920, y: 0 }));
        assert_eq!(
            monitors(&l),
            [(1, 0, -1920, 0, 1920, 1080), (VDD, 4, 0, 0, 2960, 1848)]
        );
    }

    /// Read-only on purpose: it must be safe to run on the owner's PC at any time.
    #[test]
    fn reading_the_real_layout_works_or_fails_cleanly() {
        if let Ok(l) = Layout::active() {
            assert_eq!(l.describe().len(), l.paths.len());
        }
        if let Ok(v) = Vdd::detect() {
            assert!(v.modes().is_ok());
        }
    }
}
