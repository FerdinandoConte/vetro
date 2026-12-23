//! The Virtual Display Driver's monitor, driven through the Windows display configuration
//! (ADR-0021).
//!
//! The driver plugs its monitor in when its device starts and has no working way to unplug it:
//! `<count>0</count>` is read as 1, and every pipe command that reloads the driver crashes its
//! host process. So the monitor stays plugged in, and "create" and "remove" put it on the
//! desktop and take it off, as Win+P does. No administrator rights, pipe or settings file.
//!
//! Nothing here uses `SDC_SAVE_TO_DATABASE`: the modes Windows keeps for the owner's monitors are
//! theirs, and a layout saved while the virtual monitor duplicates the panel would make the
//! duplicate's mode the panel's own. Windows still notes the kind of layout (Win+P) by itself
//! (ADR-0021), so going back sets the kind first and then the exact layout.

pub use crate::Preset;
use crate::{Error, Mode, Monitor, Snapshot, VirtualDisplay};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows::Win32::Devices::Display::{
    DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
    DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_MODE_INFO_0,
    DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE, DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED,
    DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL, DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EMBEDDED,
    DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_PIXELFORMAT_32BPP, DISPLAYCONFIG_RATIONAL,
    DISPLAYCONFIG_ROTATION_IDENTITY, DISPLAYCONFIG_SCANLINE_ORDERING_PROGRESSIVE,
    DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_SOURCE_MODE, DISPLAYCONFIG_TARGET_DEVICE_NAME,
    DISPLAYCONFIG_TOPOLOGY_ID, DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes,
    QDC_ALL_PATHS, QDC_DATABASE_CURRENT, QDC_ONLY_ACTIVE_PATHS, QUERY_DISPLAY_CONFIG_FLAGS,
    QueryDisplayConfig, SDC_ALLOW_CHANGES, SDC_ALLOW_PATH_ORDER_CHANGES, SDC_APPLY,
    SDC_TOPOLOGY_CLONE, SDC_TOPOLOGY_EXTEND, SDC_TOPOLOGY_INTERNAL, SDC_TOPOLOGY_SUPPLIED,
    SDC_USE_SUPPLIED_DISPLAY_CONFIG, SDC_VALIDATE, SET_DISPLAY_CONFIG_FLAGS, SetDisplayConfig,
};
use windows::Win32::Foundation::{
    ERROR_ALREADY_EXISTS, ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, GetLastError, HANDLE, LUID,
    POINTL,
};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
use windows::Win32::Graphics::Gdi::{
    DEVMODEW, DISPLAY_DEVICEW, DISPLAYCONFIG_PATH_ACTIVE, ENUM_CURRENT_SETTINGS,
    ENUM_DISPLAY_SETTINGS_MODE, EnumDisplayDevicesW, EnumDisplaySettingsW,
};
use windows::Win32::System::Threading::CreateMutexW;
use windows::core::{HSTRING, Owned, PCWSTR};

/// Hardware id in the driver's `MttVDD.inf`.
const HARDWARE_ID: &str = r"Root\MttVDD";
/// Manufacturer and product of the EDID built into the driver (bytes 8..12: 36 94 37 13).
const EDID: (u16, u16) = (0x9436, 0x1337);
/// `DISPLAYCONFIG_PATH_MODE_IDX_INVALID`: Windows picks the mode (from the refresh rate).
const NO_MODE: u32 = u32::MAX;
/// How long Windows may take to show a change that it already reported as done.
const SETTLE: Duration = Duration::from_secs(2);

/// The right to change the displays, held by one program at a time in a logon session: two would
/// each take the other's change for the owner's layout. Windows frees it when the process ends,
/// however it ends.
pub struct DisplayLock {
    _name: Owned<HANDLE>,
}

impl DisplayLock {
    const NAME: &str = r"Local\vetro-virtual-display";

    /// `None`: another program holds it.
    pub fn take() -> Result<Option<Self>, Error> {
        let (lock, first) = Self::open(Self::NAME)?;
        Ok(first.then_some(lock))
    }

    /// Keeps the lock that the parent process took, also after the parent is gone.
    pub fn share() -> Result<Self, Error> {
        Ok(Self::open(Self::NAME)?.0)
    }

    /// The lock is the existence of the named object; its mutex is never waited on, so it has no
    /// owning thread. The flag: this call created it.
    fn open(name: &str) -> Result<(Self, bool), Error> {
        // Outlives the block: freeing it could change the last error.
        let name = HSTRING::from(name);
        // SAFETY: a live NUL-terminated name; the new handle is owned from here on. The last
        // error is read before any other call.
        unsafe {
            let h = CreateMutexW(None, false, &name)
                .map_err(|e| Error::Os(format!("CreateMutex: {e}")))?;
            let first = GetLastError() != ERROR_ALREADY_EXISTS;
            let _name = Owned::new(h);
            Ok((Self { _name }, first))
        }
    }
}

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

impl Preset {
    fn flag(self) -> SET_DISPLAY_CONFIG_FLAGS {
        match self {
            Self::PanelOnly => SDC_TOPOLOGY_INTERNAL,
            Self::Duplicate => SDC_TOPOLOGY_CLONE,
            Self::Extend => SDC_TOPOLOGY_EXTEND,
        }
    }
}

/// What Windows says to each change it is asked about.
pub type Answers = Vec<(&'static str, Result<(), Error>)>;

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

/// Monitor, rectangle, refresh rate and rotation.
type Facts = ((i32, u32, u32), Option<(i32, i32, u32, u32)>, u64, i32);

fn target_key(p: &DISPLAYCONFIG_PATH_INFO) -> (i32, u32, u32) {
    let t = &p.targetInfo;
    (t.adapterId.HighPart, t.adapterId.LowPart, t.id)
}

fn as_source(m: &DISPLAYCONFIG_MODE_INFO) -> Option<DISPLAYCONFIG_SOURCE_MODE> {
    if m.infoType != DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE {
        return None;
    }
    // SAFETY: `infoType` says this union member is the valid one.
    Some(unsafe { m.Anonymous.sourceMode })
}

/// Whether the monitor is the PC's own panel: Windows has three values for that.
fn built_in(p: &DISPLAYCONFIG_PATH_INFO) -> bool {
    [
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL,
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED,
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EMBEDDED,
    ]
    .contains(&p.targetInfo.outputTechnology)
}

fn overlap(a: &DISPLAYCONFIG_SOURCE_MODE, b: &DISPLAYCONFIG_SOURCE_MODE) -> bool {
    let apart = |p: i32, len: u32, q: i32| i64::from(p) + i64::from(len) <= i64::from(q);
    !(apart(a.position.x, a.width, b.position.x)
        || apart(b.position.x, b.width, a.position.x)
        || apart(a.position.y, a.height, b.position.y)
        || apart(b.position.y, b.height, a.position.y))
}

/// Whether they share a part of an edge; a corner is not enough.
fn touch(a: &DISPLAYCONFIG_SOURCE_MODE, b: &DISPLAYCONFIG_SOURCE_MODE) -> bool {
    let end = |p: i32, len: u32| i64::from(p) + i64::from(len);
    let meet = |p, len, q, q_len| end(p, len) == i64::from(q) || end(q, q_len) == i64::from(p);
    let beside = |p, len, q, q_len| end(p, len) > i64::from(q) && end(q, q_len) > i64::from(p);
    let (p, q) = (a.position, b.position);
    (meet(p.x, a.width, q.x, b.width) && beside(p.y, a.height, q.y, b.height))
        || (meet(p.y, a.height, q.y, b.height) && beside(p.x, a.width, q.x, b.width))
}

/// Whether the monitors form one group without a gap, as Windows wants them.
fn connected(mut rest: Vec<DISPLAYCONFIG_SOURCE_MODE>) -> bool {
    let mut group: Vec<_> = rest.pop().into_iter().collect();
    while let Some(i) = rest.iter().position(|s| group.iter().any(|g| touch(g, s))) {
        group.push(rest.swap_remove(i));
    }
    rest.is_empty()
}

impl Layout {
    /// Reads the active layout (changes nothing).
    pub fn active() -> Result<Self, Error> {
        Self::query(QDC_ONLY_ACTIVE_PATHS)
    }

    /// Reads the layout Windows has saved for the connected monitors, which is what it goes back
    /// to after a restart (changes nothing).
    pub fn saved() -> Result<Self, Error> {
        Self::query(QDC_DATABASE_CURRENT)
    }

    fn query(flags: QUERY_DISPLAY_CONFIG_FLAGS) -> Result<Self, Error> {
        // The sizes can change between the two calls.
        for _ in 0..5 {
            let (mut np, mut nm) = (0, 0);
            // SAFETY: out-pointers to locals.
            let e = unsafe { GetDisplayConfigBufferSizes(flags, &mut np, &mut nm) };
            if e != ERROR_SUCCESS {
                return Err(Error::Os(format!("GetDisplayConfigBufferSizes: {}", e.0)));
            }
            let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
            let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
            let mut topology = DISPLAYCONFIG_TOPOLOGY_ID::default();
            // SAFETY: the arrays hold the `np` and `nm` elements the call is told about; the
            // topology is wanted with QDC_DATABASE_CURRENT and must be null otherwise.
            let e = unsafe {
                QueryDisplayConfig(
                    flags,
                    &mut np,
                    paths.as_mut_ptr(),
                    &mut nm,
                    modes.as_mut_ptr(),
                    (flags == QDC_DATABASE_CURRENT).then_some(&raw mut topology),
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

    /// Makes this the active layout, without asking Windows to save it (module docs).
    pub fn apply(&self) -> Result<(), Error> {
        set(
            Some((&self.paths, &self.modes)),
            SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES,
        )
    }

    /// Whether the virtual monitor is on the desktop, as its own area or as a copy.
    pub fn has_vdd(&self) -> bool {
        self.find(is_vdd).is_some()
    }

    /// Asks Windows whether it would take this layout and the other changes Vetro makes from
    /// here. Changes nothing.
    pub fn validate(&self) -> Answers {
        let supplied = SDC_USE_SUPPLIED_DISPLAY_CONFIG;
        let off = self.off_requests(is_vdd);
        let mut all = vec![
            ("this layout, exactly", self, supplied),
            (
                "this layout, changes allowed",
                self,
                supplied | SDC_ALLOW_CHANGES,
            ),
        ];
        all.extend(off.iter().map(|(what, l, flags)| (*what, l, *flags)));
        let mut out: Vec<_> = all
            .into_iter()
            .map(|(what, l, flags)| {
                (
                    what,
                    config(Some((&l.paths, &l.modes)), SDC_VALIDATE | flags),
                )
            })
            .collect();
        for (what, p) in [
            ("extend", Preset::Extend),
            ("duplicate", Preset::Duplicate),
            ("PC screen only", Preset::PanelOnly),
        ] {
            out.push((what, config(None, SDC_VALIDATE | p.flag())));
        }
        out
    }

    /// The Win+P choice closest to this layout.
    pub fn preset(&self) -> Preset {
        self.preset_with(is_vdd)
    }

    fn preset_with(&self, is_vdd: impl Fn(&DISPLAYCONFIG_PATH_INFO) -> bool) -> Preset {
        match self.find(is_vdd) {
            None => Preset::PanelOnly,
            Some(i) if self.extended(i) => Preset::Extend,
            Some(_) => Preset::Duplicate,
        }
    }

    /// Each monitor with its rectangle, refresh rate (in 1/100 Hz) and rotation, in a fixed order.
    fn facts(&self) -> Vec<Facts> {
        let mut f: Vec<_> = self
            .paths
            .iter()
            .map(|p| {
                let r = p.targetInfo.refreshRate;
                let hz = u64::from(r.Numerator) * 100 / u64::from(r.Denominator.max(1));
                let at = self
                    .source(p)
                    .map(|s| (s.position.x, s.position.y, s.width, s.height));
                (target_key(p), at, hz, p.targetInfo.rotation.0)
            })
            .collect();
        f.sort_unstable();
        f
    }

    /// [`Snapshot::layout`]. Without the adapters' LUIDs: they change at each restart.
    fn text(&self) -> String {
        let mut monitors: Vec<_> = self
            .facts()
            .into_iter()
            .map(|((_, _, id), at, hz, _)| match at {
                Some((x, y, w, h)) => format!("{id}:{w}x{h}{x:+}{y:+}@{hz}"),
                None => format!("{id}:@{hz}"),
            })
            .collect();
        monitors.sort_unstable();
        monitors.join(" ")
    }

    /// [`Snapshot::places`].
    fn places(&self, is_vdd: impl Fn(&DISPLAYCONFIG_PATH_INFO) -> bool) -> Vec<(u32, i32, i32)> {
        let others = self.paths.iter().filter(|p| !is_vdd(p));
        let mut places: Vec<_> = others
            .filter_map(|p| self.source(p).map(|s| (p.targetInfo.id, s.position)))
            .map(|(id, at)| (id, at.x, at.y))
            .collect();
        places.sort_unstable();
        places
    }

    /// This layout with its monitors moved to `places`. `None` when they are there already, when
    /// `places` is of other monitors, or when they would overlap or leave a gap (a size can have
    /// changed since, or the virtual monitor was between them).
    fn moved_to(&self, places: &[(u32, i32, i32)]) -> Option<Self> {
        let now = self.places(|_| false);
        if now == places || !now.iter().map(|p| p.0).eq(places.iter().map(|p| p.0)) {
            return None;
        }
        let mut out = self.clone();
        for p in &self.paths {
            let &(_, x, y) = places.iter().find(|at| at.0 == p.targetInfo.id)?;
            let m = out.modes.get_mut(source_idx(p) as usize)?;
            let mut s = as_source(m)?;
            s.position = POINTL { x, y };
            m.Anonymous = DISPLAYCONFIG_MODE_INFO_0 { sourceMode: s };
        }
        let all: Vec<_> = out.modes.iter().filter_map(as_source).collect();
        let clash = (1..all.len()).any(|i| all[..i].iter().any(|s| overlap(s, &all[i])));
        (!clash && connected(all)).then_some(out)
    }

    /// The same monitors in the same modes and places.
    pub fn same(&self, other: &Self) -> bool {
        self.facts() == other.facts()
    }

    /// Whether the owner's monitors are in `now` as in this layout: the same ones, in the same
    /// modes, places and rotations. `None`: the virtual monitor was a copy here, and then the
    /// monitor it copied gets its own mode back.
    pub fn others_kept(&self, now: &Self) -> Option<bool> {
        self.others_kept_with(now, is_vdd)
    }

    fn others_kept_with(
        &self,
        now: &Self,
        is_vdd: impl Fn(&DISPLAYCONFIG_PATH_INFO) -> bool,
    ) -> Option<bool> {
        (self.preset_with(&is_vdd) != Preset::Duplicate)
            .then(|| self.same_others_with(now, &is_vdd))
    }

    /// This layout, to go back to.
    pub fn snapshot(self) -> Snapshot {
        Snapshot {
            preset: self.preset(),
            layout: self.text(),
            only: self.has_vdd() && self.other_targets(is_vdd).is_empty(),
            places: self.places(is_vdd),
            exact: Some(self),
        }
    }

    fn same_others_with(
        &self,
        other: &Self,
        is_vdd: impl Fn(&DISPLAYCONFIG_PATH_INFO) -> bool,
    ) -> bool {
        let others = |l: &Self| Self {
            paths: l.paths.iter().copied().filter(|p| !is_vdd(p)).collect(),
            modes: l.modes.clone(),
        };
        others(self).same(&others(other))
    }

    /// One line per active monitor, for logs and the spike tool.
    pub fn describe(&self) -> Vec<String> {
        self.describe_if(|_| true)
    }

    /// [`Layout::describe`] without the virtual monitor.
    pub fn describe_others(&self) -> Vec<String> {
        self.describe_if(|p| !is_vdd(p))
    }

    fn describe_if(&self, wanted: impl Fn(&DISPLAYCONFIG_PATH_INFO) -> bool) -> Vec<String> {
        self.paths
            .iter()
            .filter(|p| wanted(p))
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

    /// Of all the paths Windows could use (this layout), one to the virtual monitor from a source
    /// that `others` do not use. A source is one desktop area, and only Windows knows which ones
    /// an adapter has.
    fn free_path(
        &self,
        others: &Self,
        is_vdd: impl Fn(&DISPLAYCONFIG_PATH_INFO) -> bool,
    ) -> Option<DISPLAYCONFIG_PATH_INFO> {
        let used = |p: &DISPLAYCONFIG_PATH_INFO| {
            others.paths.iter().any(|o| source_key(o) == source_key(p))
        };
        let mut all = self.paths.iter().copied();
        // Availability first: most paths lead to connectors with nothing on them, and `is_vdd`
        // is a system call.
        all.find(|p| p.targetInfo.targetAvailable.as_bool() && !used(p) && is_vdd(p))
    }

    /// Whether path `i` shows its own desktop area, not a copy of another monitor's.
    fn extended(&self, i: usize) -> bool {
        let key = source_key(&self.paths[i]);
        self.paths.iter().filter(|p| source_key(p) == key).count() == 1
    }

    /// Whether the virtual monitor has its own desktop area and is not turned.
    fn upright(&self, is_vdd: impl Fn(&DISPLAYCONFIG_PATH_INFO) -> bool) -> bool {
        self.find(is_vdd).is_some_and(|i| {
            self.extended(i) && self.paths[i].targetInfo.rotation == DISPLAYCONFIG_ROTATION_IDENTITY
        })
    }

    /// The layout with only the paths `wanted`, and only the modes they use. If the primary (the
    /// source at the origin) goes, the first remaining source takes its place.
    fn keep(&self, wanted: impl Fn(&DISPLAYCONFIG_PATH_INFO) -> bool) -> Self {
        let mut out = Self {
            paths: self.paths.iter().copied().filter(|p| wanted(p)).collect(),
            modes: Vec::new(),
        };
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

    /// The other monitors' paths without any mode, so that Windows uses the ones it remembers.
    /// This layout's modes would be wrong: a panel that the virtual monitor duplicates runs in
    /// a mode both can show, not in its own.
    fn others_unset(
        &self,
        is_vdd: impl Fn(&DISPLAYCONFIG_PATH_INFO) -> bool,
    ) -> Vec<DISPLAYCONFIG_PATH_INFO> {
        let mut paths: Vec<_> = self.paths.iter().copied().filter(|p| !is_vdd(p)).collect();
        for p in &mut paths {
            p.sourceInfo.Anonymous.modeInfoIdx = NO_MODE;
            p.targetInfo.Anonymous.modeInfoIdx = NO_MODE;
        }
        paths
    }

    /// The ways to take the virtual monitor off, in the order to try them. Only
    /// `SDC_TOPOLOGY_SUPPLIED` takes the modes Windows keeps for the other monitors, and it fails
    /// if Windows has never shown them on their own. Then, as Microsoft's documentation advises,
    /// the same paths with `SDC_USE_SUPPLIED_DISPLAY_CONFIG`, for which Windows picks the best
    /// modes; last, the other monitors as they are now.
    fn off_requests(
        &self,
        is_vdd: impl Fn(&DISPLAYCONFIG_PATH_INFO) -> bool,
    ) -> [(&'static str, Self, SET_DISPLAY_CONFIG_FLAGS); 3] {
        let paths = self.others_unset(&is_vdd);
        let modes = Vec::new();
        let unset = Self { paths, modes };
        let supplied = SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES;
        [
            (
                "without the virtual monitor, modes Windows keeps",
                unset.clone(),
                SDC_TOPOLOGY_SUPPLIED | SDC_ALLOW_PATH_ORDER_CHANGES,
            ),
            ("without it, modes Windows picks", unset, supplied),
            (
                "without it, the others' modes now",
                self.keep(|p| !is_vdd(p)),
                supplied,
            ),
        ]
    }

    /// The monitors other than the virtual one, in a fixed order.
    fn other_targets(
        &self,
        is_vdd: impl Fn(&DISPLAYCONFIG_PATH_INFO) -> bool,
    ) -> Vec<(i32, u32, u32)> {
        let mut t: Vec<_> = self
            .paths
            .iter()
            .filter(|p| !is_vdd(p))
            .map(target_key)
            .collect();
        t.sort_unstable();
        t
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
        // Windows sets only the paths with this flag, and a path that is off comes without it.
        path.flags |= DISPLAYCONFIG_PATH_ACTIVE;
        // No target mode: Windows builds it from the refresh rate.
        path.targetInfo.Anonymous.modeInfoIdx = NO_MODE;
        path.targetInfo.refreshRate = DISPLAYCONFIG_RATIONAL {
            Numerator: mode.refresh_hz,
            Denominator: 1,
        };
        path.targetInfo.scanLineOrdering = DISPLAYCONFIG_SCANLINE_ORDERING_PROGRESSIVE;
        // Windows gives back the rotation the owner set in an earlier session (#192).
        path.targetInfo.rotation = DISPLAYCONFIG_ROTATION_IDENTITY;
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
    flags: SET_DISPLAY_CONFIG_FLAGS,
) -> Result<(), Error> {
    config(layout, SDC_APPLY | flags)
}

fn config(
    layout: Option<(&[DISPLAYCONFIG_PATH_INFO], &[DISPLAYCONFIG_MODE_INFO])>,
    flags: SET_DISPLAY_CONFIG_FLAGS,
) -> Result<(), Error> {
    let paths = layout.map(|l| l.0);
    // No modes must be a null pointer, not an empty array.
    let modes = layout.map(|l| l.1).filter(|m| !m.is_empty());
    // SAFETY: the slices outlive the call, which only reads them.
    match unsafe { SetDisplayConfig(paths, modes, flags) } {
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

    /// Asks Windows whether `create` could add the monitor in `mode` to the others as they are
    /// now, in each way it would try. Changes nothing.
    pub fn validate(&self, mode: Mode) -> Result<Answers, Error> {
        let others = Layout::active()?.keep(|p| !is_vdd(p));
        let path = Layout::query(QDC_ALL_PATHS)?.free_path(&others, is_vdd);
        let l = others.with(path.ok_or_else(no_path)?, None, mode)?;
        Ok(ADD
            .map(|(what, flags)| {
                let r = config(Some((&l.paths, &l.modes)), SDC_VALIDATE | flags);
                (what, r)
            })
            .into())
    }
}

/// How to add the virtual monitor: without the second flag Windows takes the owner's monitors
/// exactly as given or refuses. After a refusal its documentation asks for the flag.
const ADD: [(&str, SET_DISPLAY_CONFIG_FLAGS); 2] = [
    (
        "the virtual monitor added, exactly",
        SDC_USE_SUPPLIED_DISPLAY_CONFIG,
    ),
    (
        "the virtual monitor added, changes allowed",
        SET_DISPLAY_CONFIG_FLAGS(SDC_USE_SUPPLIED_DISPLAY_CONFIG.0 | SDC_ALLOW_CHANGES.0),
    ),
];

fn no_path() -> Error {
    Error::Os(
        "Windows has no free output for the virtual monitor. Turn one monitor off in Windows \
         Settings, System, Display, or restart the PC; then connect the tablet again"
            .into(),
    )
}

fn add(d: &mut impl Desktop, l: &Layout) -> Result<(), Error> {
    let [(_, exactly), (_, changes_allowed)] = ADD;
    d.add(l, exactly).or_else(|_| d.add(l, changes_allowed))
}

/// Puts the virtual monitor on the desktop in `mode`, next to the owner's monitors as they are.
///
/// Not with Win+P's "Extend": that is the last extended layout Windows saved, and with a second
/// monitor of the owner's it is the one with just those two (#202).
fn attach(
    d: &mut impl Desktop,
    before: &Layout,
    mode: Mode,
    is_vdd: impl Fn(&DISPLAYCONFIG_PATH_INFO) -> bool,
) -> Result<(), Error> {
    let (others, path, was, choose) = match before.find(&is_vdd) {
        Some(i) if before.extended(i) => {
            let p = before.paths[i];
            let others = before.keep(|p| !is_vdd(p));
            (others, p, before.source(&p), "Disconnect this display")
        }
        on => {
            let others = if on.is_some() {
                // A copy: the monitor it copies runs in a mode both can show. Taking the copy off
                // first gives that monitor its own mode back.
                take_off(d, before, &is_vdd)?;
                let now = d.active()?;
                now.moved_to(&before.places(&is_vdd)).unwrap_or(now)
            } else {
                before.clone()
            };
            let path = settle(|| Ok(d.paths()?.free_path(&others, &is_vdd)))?;
            let path = path.ok_or_else(no_path)?;
            (others, path, None, "Extend desktop to this display")
        }
    };
    add(d, &others.with(path, was, mode)?)
        .and_then(|()| {
            // Windows may have changed them when it was allowed to.
            settle(|| {
                let now = d.active()?;
                Ok(now.same_others_with(&others, &is_vdd).then_some(()))
            })?
            .ok_or_else(|| Error::Os("it would change your other monitors".into()))
        })
        .map_err(|e| {
            Error::Os(format!(
                "Windows did not turn the virtual monitor on in {mode} ({e}). In Windows Settings, \
                 System, Display, select it and choose \"{choose}\", then connect the tablet again"
            ))
        })
}

/// Takes the virtual monitor off the desktop; the others get the modes Windows remembers.
fn take_off(
    d: &mut impl Desktop,
    active: &Layout,
    is_vdd: impl Fn(&DISPLAYCONFIG_PATH_INFO) -> bool,
) -> Result<(), Error> {
    let requests = active.off_requests(&is_vdd);
    if requests[0].1.paths.is_empty() {
        return Err(Error::OnlyDisplay);
    }
    let mut failed = Vec::new();
    let mut result = Ok(());
    let mut last = "";
    for (what, l, flags) in &requests {
        last = what;
        result = d.request(l, *flags);
        match &result {
            Ok(()) => break,
            Err(e) => failed.push(format!("{what}: {e}")),
        }
    }
    if result.is_ok() {
        result = settle(|| Ok(d.active()?.find(&is_vdd).is_none().then_some(()))).and_then(|off| {
            off.ok_or_else(|| Error::Os("Windows left the virtual monitor on".into()))
        });
        if let Err(e) = &result {
            failed.push(format!("{last}: {e}"));
        }
    }
    let failed = failed.join("; ");
    d.note(match &result {
        Ok(()) if failed.is_empty() => None,
        // Normal when Windows keeps no modes for these monitors on their own (#149).
        Ok(()) => Some(format!(
            "virtual monitor taken off by a fallback ({last}); refused before it: {failed}"
        )),
        Err(_) => Some(format!("removing the virtual monitor failed: {failed}")),
    });
    result
}

/// [`take_off`], then the owner's monitors back where they were `before`: Windows places them when
/// the virtual one comes and when it goes, and may choose other places (#162).
fn take_off_and_place(
    d: &mut impl Desktop,
    active: &Layout,
    before: &Snapshot,
    is_vdd: impl Fn(&DISPLAYCONFIG_PATH_INFO) -> bool,
) -> Result<(), Error> {
    take_off(d, active, is_vdd)?;
    // The virtual monitor is off, which is what counts: a place that is refused is only logged.
    if let Some(l) = d.active().ok().and_then(|now| now.moved_to(&before.places))
        && let Err(e) = d.apply(&l)
    {
        eprintln!("vetro-display: the other monitors did not go back to their places: {e}");
    }
    Ok(())
}

/// What [`attach`], [`put_back`] and `remove` do to the desktop, so that a test can refuse a step.
trait Desktop {
    fn active(&mut self) -> Result<Layout, Error>;
    /// Every path Windows could use, also those that are off.
    fn paths(&mut self) -> Result<Layout, Error>;
    /// Makes `l` the active layout, in one of the ways of [`ADD`].
    fn add(&mut self, l: &Layout, flags: SET_DISPLAY_CONFIG_FLAGS) -> Result<(), Error>;
    fn apply(&mut self, l: &Layout) -> Result<(), Error>;
    fn preset(&mut self, p: Preset) -> Result<(), Error>;
    /// One of [`Layout::off_requests`].
    fn request(&mut self, l: &Layout, flags: SET_DISPLAY_CONFIG_FLAGS) -> Result<(), Error>;
    /// What a removal has to say in the log; `None` when it went the first way.
    fn note(&mut self, line: Option<String>);
    fn pause(&mut self);
}

struct Windows;

impl Desktop for Windows {
    fn active(&mut self) -> Result<Layout, Error> {
        Layout::active()
    }
    fn paths(&mut self) -> Result<Layout, Error> {
        Layout::query(QDC_ALL_PATHS)
    }
    fn add(&mut self, l: &Layout, flags: SET_DISPLAY_CONFIG_FLAGS) -> Result<(), Error> {
        set(Some((&l.paths, &l.modes)), flags)
    }
    fn apply(&mut self, l: &Layout) -> Result<(), Error> {
        l.apply()
    }
    fn preset(&mut self, p: Preset) -> Result<(), Error> {
        set(None, p.flag())
    }
    fn request(&mut self, l: &Layout, flags: SET_DISPLAY_CONFIG_FLAGS) -> Result<(), Error> {
        set(Some((&l.paths, &l.modes)), flags)
    }
    fn note(&mut self, line: Option<String>) {
        // The last removal's line, so that a retry every 10 s does not log it again.
        static LOGGED: Mutex<Option<String>> = Mutex::new(None);
        let mut logged = LOGGED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *logged != line {
            if let Some(l) = &line {
                eprintln!("vetro-display: {l}");
            }
            *logged = line;
        }
    }
    fn pause(&mut self) {
        std::thread::sleep(Duration::from_secs(1));
    }
}

/// Goes back to the layout `found`. `Ok(true)`: exactly. `Ok(false)`: Windows refused that, and
/// the desktop is in the closest state it accepted.
pub fn put_back(found: &Layout) -> Result<bool, Error> {
    put_back_on(&mut Windows, found, is_vdd)
}

fn put_back_on(
    d: &mut impl Desktop,
    found: &Layout,
    is_vdd: impl Fn(&DISPLAYCONFIG_PATH_INFO) -> bool,
) -> Result<bool, Error> {
    let mut last = Error::Os("Windows applied another layout".into());
    // Windows notes the kind of layout (Win+P) only from a preset or a removal, not from an
    // exact layout: set the kind first, so that it keeps the owner's after a restart. Windows'
    // Duplicate preset duplicates every monitor, so with more than one other it is left out.
    let kind = match found.preset_with(&is_vdd) {
        Preset::Duplicate if found.other_targets(&is_vdd).len() != 1 => None,
        k => Some(k),
    };
    if let (Some(k), Ok(now)) = (kind, d.active())
        && now.preset_with(&is_vdd) != k
    {
        match to_kind(d, &now, k, &is_vdd) {
            Ok(()) => d.pause(),
            Err(e) => eprintln!(
                "vetro-display: Windows refused the kind of layout {k:?} ({e}); its own record \
                 may still say otherwise after a restart"
            ),
        }
    }
    for i in 0..3 {
        if i > 0 {
            d.pause();
        }
        match d.apply(found).and_then(|()| d.active()) {
            Ok(now) if now.same(found) => return Ok(true),
            Ok(_) => {}
            Err(e) => last = e,
        }
    }
    // A duplicate's path may not exist while the desktop is extended. Let Windows make the same
    // kind of layout, then ask for the exact one again.
    let mut go = |kind| {
        let now = d.active()?;
        to_kind(d, &now, kind, &is_vdd)
    };
    if go(kind.unwrap_or(Preset::PanelOnly)).is_err() {
        // The next best is the owner's monitors alone.
        if go(Preset::PanelOnly).is_ok() {
            return Ok(false);
        }
        // The last resort, so that the owner has a screen: Win+P's "PC screen only". It turns
        // every external monitor off, and the other presets may keep the virtual one: so not
        // while an external one is on.
        let external = |p: &DISPLAYCONFIG_PATH_INFO| !is_vdd(p) && !built_in(p);
        return match d.active() {
            Ok(now) if !now.paths.iter().any(external) => d
                .preset(Preset::PanelOnly)
                .map(|()| false)
                .map_err(|_| last),
            _ => Err(last),
        };
    }
    d.pause();
    Ok(d.active().is_ok_and(|now| now.same(found))
        || (d.apply(found).is_ok() && d.active().is_ok_and(|now| now.same(found))))
}

/// [`VirtualDisplay::remove`].
fn remove_on(
    d: &mut impl Desktop,
    before: &Snapshot,
    is_vdd: impl Fn(&DISPLAYCONFIG_PATH_INFO) -> bool,
) -> Result<(), Error> {
    let active = d.active()?;
    if active.find(&is_vdd).is_none() {
        return Ok(());
    }
    let others = active.other_targets(&is_vdd);
    match (&before.exact, before.preset) {
        (_, Preset::PanelOnly) => take_off_and_place(d, &active, before, is_vdd),
        (Some(found), _) if found.other_targets(&is_vdd) == others => {
            if !put_back_on(d, found, is_vdd)? {
                eprintln!("vetro-display: the earlier layout came back only in part");
            }
            Ok(())
        }
        // Another process saw the layout, or the owner plugged or unplugged a monitor since: it
        // cannot come back exactly. The monitor was on before Vetro, so it stays on.
        (_, Preset::Extend) => Ok(()),
        (_, Preset::Duplicate) => {
            // shortcut: Windows' preset duplicates every monitor, so with more than one other the
            // virtual one goes off instead; store the whole layout if that matters to somebody.
            if active.preset_with(&is_vdd) == Preset::Duplicate
                || (others.len() == 1 && duplicate(d, &is_vdd))
            {
                return Ok(());
            }
            // Nobody sees the copy: off is the next best, better than a desktop nobody sees.
            let now = d.active()?;
            match now.find(&is_vdd) {
                Some(_) => take_off_and_place(d, &now, before, is_vdd),
                None => Ok(()),
            }
        }
    }
}

fn duplicate(d: &mut impl Desktop, is_vdd: impl Fn(&DISPLAYCONFIG_PATH_INFO) -> bool) -> bool {
    if d.preset(Preset::Duplicate).is_err() {
        return false;
    }
    d.pause();
    d.active()
        .is_ok_and(|now| now.preset_with(is_vdd) == Preset::Duplicate)
}

/// Makes the desktop `preset`'s kind of layout; "PC screen only" as a removal of the virtual
/// monitor, because the Win+P preset could also drop a screen of the owner's.
fn to_kind(
    d: &mut impl Desktop,
    now: &Layout,
    preset: Preset,
    is_vdd: impl Fn(&DISPLAYCONFIG_PATH_INFO) -> bool,
) -> Result<(), Error> {
    match preset {
        Preset::PanelOnly if now.find(&is_vdd).is_some() => take_off(d, now, is_vdd),
        Preset::PanelOnly => Ok(()),
        p => d.preset(p),
    }
}

/// Logs what a change did to the owner's monitors; nothing when they are as before.
fn log_others(what: &str, before: &Layout) {
    let Ok(now) = Layout::active() else { return };
    let (was, is) = (before.describe_others(), now.describe_others());
    if was != is {
        eprintln!("vetro-display: {what} changed the other monitors: {was:?} -> {is:?}");
    }
}

impl VirtualDisplay for Vdd {
    fn state(&self) -> Result<Snapshot, Error> {
        Ok(Layout::active()?.snapshot())
    }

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
        let ready = before.upright(is_vdd) && device.current() == Some(mode);
        let name = text(&device.0);
        let adapter = if ready {
            Ok(())
        } else {
            attach(&mut Windows, &before, mode, is_vdd).and_then(|()| {
                settle(|| Ok((device.current() == Some(mode)).then_some(())))?.ok_or_else(|| {
                    let got = device.current().map_or("off".into(), |m| m.to_string());
                    Error::Os(format!("the virtual monitor is {got}, wanted {mode}"))
                })
            })
        }
        .and_then(|()| {
            settle(|| render_adapter(&name))?
                .ok_or_else(|| Error::Os(format!("no DXGI output is {name}")))
        });
        match adapter {
            Ok(adapter_luid) => {
                log_others("turning the virtual monitor on", &before);
                Ok(Monitor { name, adapter_luid })
            }
            Err(e) if ready => Err(e),
            Err(e) => Err(match put_back(&before) {
                Ok(true) => e,
                Ok(false) => Error::Os(format!("{e}; the previous layout came back only in part")),
                Err(r) => Error::Os(format!(
                    "{e}; the previous layout was not restored: {r}. If the virtual monitor is \
                     still on, select it in Windows Settings, System, Display and choose \
                     \"Disconnect this display\""
                )),
            }),
        }
    }

    fn remove(&mut self, before: &Snapshot) -> Result<(), Error> {
        let active = Layout::active()?;
        remove_on(&mut Windows, before, is_vdd)?;
        log_others("putting the virtual monitor back", &active);
        Ok(())
    }
}

#[cfg(test)]
mod invariants;

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Devices::Display::{
        DISPLAYCONFIG_ROTATION_ROTATE90, DISPLAYCONFIG_ROTATION_ROTATE180,
        DISPLAYCONFIG_ROTATION_ROTATE270,
    };

    pub(super) const VDD: u32 = 100;
    pub(super) const M60: Mode = Mode {
        width: 2960,
        height: 1848,
        refresh_hz: 60,
    };

    /// `(target id, source id, x, y, width, height)`; paths with the same source id share its
    /// mode, as Windows returns a duplicated screen. Target modes come first, so every index
    /// moves when a path goes.
    pub(super) fn layout(monitors: &[(u32, u32, i32, i32, u32, u32)]) -> Layout {
        let mut l = Layout {
            paths: Vec::new(),
            modes: Vec::new(),
        };
        for &(target, source, x, y, width, height) in monitors {
            let mut p = DISPLAYCONFIG_PATH_INFO::default();
            p.targetInfo.id = target;
            if target == PANEL.0 {
                p.targetInfo.outputTechnology = DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL;
            }
            p.targetInfo.targetAvailable = true.into();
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
    pub(super) fn monitors(l: &Layout) -> Vec<(u32, u32, i32, i32, u32, u32)> {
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

    pub(super) fn vdd(p: &DISPLAYCONFIG_PATH_INFO) -> bool {
        p.targetInfo.id == VDD
    }

    const PANEL: (u32, u32, i32, i32, u32, u32) = (1, 0, 0, 0, 1920, 1080);

    #[test]
    fn windows_texts_end_at_the_first_nul_and_presets_have_their_flag() {
        let mut name = [0u16; 32];
        for (to, from) in name.iter_mut().zip(r"\\.\DISPLAY3".encode_utf16()) {
            *to = from;
        }
        assert_eq!(text(&name), r"\\.\DISPLAY3");
        assert_eq!(text(&[86, 68]), "VD", "no NUL at all");
        // SDC_TOPOLOGY_INTERNAL, _CLONE and _EXTEND.
        let flags = [Preset::PanelOnly, Preset::Duplicate, Preset::Extend].map(|p| p.flag().0);
        assert_eq!(flags, [1, 2, 4]);
    }

    #[test]
    fn the_removal_is_tried_three_ways_without_the_virtual_monitor() {
        let mut ext = layout(&[PANEL, (VDD, 4, 1920, 0, 2960, 1848)]);
        let hz = DISPLAYCONFIG_RATIONAL {
            Numerator: 59_990,
            Denominator: 1000,
        };
        ext.paths[0].targetInfo.refreshRate = hz;
        let [(_, first, _), (_, second, _), (_, third, _)] = ext.off_requests(vdd);
        for l in [&first, &second] {
            assert_eq!(l.paths.len(), 1);
            assert!(l.modes.is_empty() && source_idx(&l.paths[0]) == NO_MODE);
            let r = l.paths[0].targetInfo.refreshRate;
            assert_eq!((r.Numerator, r.Denominator), (59_990, 1000), "never 0/0");
        }
        assert_eq!(monitors(&third), [PANEL], "the panel as it is now");
    }

    #[test]
    fn removing_an_extended_monitor_keeps_the_others_as_they_were() {
        let l = layout(&[
            (VDD, 4, 1920, 0, 2960, 1848),
            PANEL,
            (2, 1, -800, 0, 800, 600),
        ]);
        let i = l.find(vdd).unwrap();
        assert!(l.extended(i));
        let out = l.keep(|p| !vdd(p));
        assert_eq!(monitors(&out), [PANEL, (2, 1, -800, 0, 800, 600)]);
        assert_eq!(out.modes.len(), 4, "the virtual monitor's modes are gone");
    }

    /// The panel's own mode, as Windows remembers it; `PANEL` is what a duplicate runs in.
    const PANEL_OWN: (u32, u32, i32, i32, u32, u32) = (1, 0, 0, 0, 2960, 1848);

    #[test]
    fn taking_the_monitor_off_leaves_the_other_modes_to_windows() {
        let dup = layout(&[PANEL, (VDD, 0, 0, 0, 1920, 1080)]);
        assert!(
            !dup.extended(1),
            "a copy of the panel is not its own screen"
        );
        let ext = layout(&[(VDD, 4, 1920, 0, 2960, 1848), PANEL]);
        for l in [dup, ext] {
            let others = l.others_unset(vdd);
            assert_eq!(others.len(), 1);
            assert_eq!(others[0].targetInfo.id, 1);
            assert_eq!(source_idx(&others[0]), NO_MODE, "not the duplicate's mode");
            assert_eq!(target_idx(&others[0]), NO_MODE);
        }
        let only = layout(&[(VDD, 4, 0, 0, 2960, 1848)]);
        assert!(only.others_unset(vdd).is_empty());
    }

    #[test]
    fn removing_the_primary_hands_the_origin_to_the_next_monitor() {
        let l = layout(&[
            (VDD, 4, 0, 0, 2960, 1848),
            (1, 0, -1920, 10, 1920, 1080),
            (2, 1, -2720, 10, 800, 600),
        ]);
        assert_eq!(
            monitors(&l.keep(|p| !vdd(p))),
            [PANEL, (2, 1, -800, 0, 800, 600)]
        );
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

    /// A desktop that refuses what a test tells it to.
    pub(super) struct Fake {
        pub(super) now: Layout,
        /// The next reads fail.
        bad_reads: u32,
        /// `apply` is refused unless the desktop is duplicated.
        needs_duplicate: bool,
        refuse_apply: bool,
        refuse: Vec<Preset>,
        presets: Vec<Preset>,
        /// What Windows saved as the last extended layout, which its Extend preset brings.
        pub(super) extended: Layout,
        /// The paths Windows could use.
        pub(super) paths: Layout,
        /// The ways of the additions, and how many are refused.
        adds: Vec<SET_DISPLAY_CONFIG_FLAGS>,
        refuse_add: usize,
        /// Windows makes this layout of an addition instead.
        makes: Option<Layout>,
        /// The modes Windows keeps for the owner's monitors on their own.
        kept: Option<Layout>,
        /// How many removal requests are refused.
        refuse_off: usize,
        /// The flags of the removal requests.
        requests: Vec<SET_DISPLAY_CONFIG_FLAGS>,
        notes: Vec<Option<String>>,
    }

    pub(super) fn fake(now: &Layout) -> Fake {
        Fake {
            now: now.clone(),
            bad_reads: 0,
            needs_duplicate: false,
            refuse_apply: false,
            refuse: Vec::new(),
            presets: Vec::new(),
            extended: layout(&[PANEL, (VDD, 4, 1920, 0, 800, 600)]),
            paths: off_path(4),
            adds: Vec::new(),
            refuse_add: 0,
            makes: None,
            kept: None,
            refuse_off: 0,
            requests: Vec::new(),
            notes: Vec::new(),
        }
    }

    /// The path from `source` to the virtual monitor, as Windows lists one that is off.
    fn off_path(source: u32) -> Layout {
        let mut l = layout(&[(VDD, source, 0, 0, 1, 1)]);
        l.modes.clear();
        l.paths[0].sourceInfo.Anonymous.modeInfoIdx = NO_MODE;
        l.paths[0].targetInfo.Anonymous.modeInfoIdx = NO_MODE;
        l
    }

    impl Desktop for Fake {
        fn paths(&mut self) -> Result<Layout, Error> {
            Ok(self.paths.clone())
        }
        fn add(&mut self, l: &Layout, flags: SET_DISPLAY_CONFIG_FLAGS) -> Result<(), Error> {
            self.adds.push(flags);
            if self.adds.len() <= self.refuse_add {
                return Err(Error::Os("error 1610".into()));
            }
            // Windows takes only the active paths.
            let on = |p: &DISPLAYCONFIG_PATH_INFO| p.flags & DISPLAYCONFIG_PATH_ACTIVE != 0;
            self.now = self
                .makes
                .clone()
                .unwrap_or_else(|| l.keep(|p| !vdd(p) || on(p)));
            Ok(())
        }
        fn active(&mut self) -> Result<Layout, Error> {
            if self.bad_reads > 0 {
                self.bad_reads -= 1;
                return Err(Error::Os("read".into()));
            }
            Ok(self.now.clone())
        }
        fn apply(&mut self, l: &Layout) -> Result<(), Error> {
            let duplicated = self.now.preset_with(vdd) == Preset::Duplicate;
            if self.refuse_apply || (self.needs_duplicate && !duplicated) {
                return Err(Error::Os("refused".into()));
            }
            self.now = l.clone();
            Ok(())
        }
        fn preset(&mut self, p: Preset) -> Result<(), Error> {
            self.presets.push(p);
            if self.refuse.contains(&p) {
                return Err(Error::Os("preset refused".into()));
            }
            self.now = match p {
                Preset::PanelOnly => layout(&[PANEL]),
                // Windows picks another size than the one found.
                Preset::Duplicate => layout(&[(1, 0, 0, 0, 800, 600), (VDD, 0, 0, 0, 800, 600)]),
                Preset::Extend => self.extended.clone(),
            };
            Ok(())
        }
        fn request(&mut self, l: &Layout, flags: SET_DISPLAY_CONFIG_FLAGS) -> Result<(), Error> {
            self.requests.push(flags);
            if self.requests.len() <= self.refuse_off {
                return Err(Error::Os("error 31".into()));
            }
            let asked = |p: &_| l.paths.iter().any(|q| target_key(q) == target_key(p));
            self.now = self.kept.clone().unwrap_or_else(|| self.now.keep(asked));
            Ok(())
        }
        fn note(&mut self, line: Option<String>) {
            self.notes.push(line);
        }
        fn pause(&mut self) {}
    }

    const EXTERNAL: (u32, u32, i32, i32, u32, u32) = (2, 1, -1920, -900, 1920, 1080);

    /// #149: two physical monitors, the engine killed, and Windows keeps no modes for the two on
    /// their own.
    #[test]
    fn a_refused_removal_falls_back_and_the_log_says_that_it_worked() {
        let supplied = SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES;
        let kept = SDC_TOPOLOGY_SUPPLIED | SDC_ALLOW_PATH_ORDER_CHANGES;
        let on = layout(&[PANEL, EXTERNAL, (VDD, 4, 1920, 0, 2960, 1848)]);
        for before in [Preset::PanelOnly, Preset::Duplicate] {
            for (refused, way) in [
                (1, "without it, modes Windows picks"),
                (2, "without it, the others' modes now"),
            ] {
                let mut d = fake(&on);
                d.refuse_off = refused;
                remove_on(&mut d, &Snapshot::new(before, ""), vdd).unwrap();
                assert_eq!(monitors(&d.now), [PANEL, EXTERNAL]);
                assert_eq!(d.requests, [kept, supplied, supplied][..=refused]);
                let [Some(line)] = &d.notes[..] else {
                    panic!("one line, not {:?}", d.notes);
                };
                assert!(
                    line.starts_with(&format!("virtual monitor taken off by a fallback ({way})"))
                        && line.matches("error 31").count() == refused,
                    "{line}"
                );
            }
        }
    }

    #[test]
    fn a_removal_refused_every_way_says_so_in_one_line() {
        let on = layout(&[PANEL, EXTERNAL, (VDD, 4, 1920, 0, 2960, 1848)]);
        let mut d = fake(&on);
        d.refuse_off = 3;
        assert!(remove_on(&mut d, &Snapshot::new(Preset::PanelOnly, ""), vdd).is_err());
        assert!(d.now.same(&on), "nothing changed");
        let [Some(line)] = &d.notes[..] else {
            panic!("one line, not {:?}", d.notes);
        };
        assert!(
            line.starts_with("removing the virtual monitor failed: ")
                && line.matches("error 31").count() == 3,
            "{line}"
        );
    }

    #[test]
    fn a_removal_that_works_the_first_way_logs_nothing() {
        let mut d = fake(&layout(&[PANEL, EXTERNAL, (VDD, 4, 1920, 0, 2960, 1848)]));
        remove_on(&mut d, &Snapshot::new(Preset::PanelOnly, ""), vdd).unwrap();
        assert_eq!(monitors(&d.now), [PANEL, EXTERNAL]);
        assert_eq!((d.requests.len(), &d.notes[..]), (1, &[None][..]));
    }

    /// #162: the virtual monitor duplicated the panel, and extending the desktop onto it moved the
    /// external monitor. The next engine knows only what the marker keeps.
    #[test]
    fn after_a_kill_a_moved_external_monitor_goes_back_to_its_place() {
        let found = layout(&[PANEL, EXTERNAL, (VDD, 0, 0, 0, 1920, 1080)]);
        let moved = (2, 1, 1920, 0, 1920, 1080);
        let on = layout(&[PANEL, moved, (VDD, 4, 3840, 0, 2960, 1848)]);
        assert_eq!(monitors(&on)[..2], [PANEL, moved], "moved by Vetro");
        for before in [Preset::PanelOnly, Preset::Duplicate] {
            for refused in 0..3 {
                let mut d = fake(&on);
                d.refuse_off = refused;
                let mut before = Snapshot::new(before, "");
                before.places = found.places(vdd);
                remove_on(&mut d, &before, vdd).unwrap();
                assert_eq!(monitors(&d.now), [PANEL, EXTERNAL], "{refused} refused");
            }
        }
        // A place that Windows refuses does not keep the virtual monitor on.
        let mut d = fake(&on);
        d.refuse_apply = true;
        let mut before = Snapshot::new(Preset::PanelOnly, "");
        before.places = found.places(vdd);
        assert_eq!(remove_on(&mut d, &before, vdd), Ok(()));
        assert_eq!(monitors(&d.now), [PANEL, moved]);
    }

    const EXACT: SET_DISPLAY_CONFIG_FLAGS = SDC_USE_SUPPLIED_DISPLAY_CONFIG;

    /// #202: with a second monitor, the last extended layout Windows saved is the present one, so
    /// its Extend preset turns nothing on.
    #[test]
    fn the_virtual_monitor_is_added_to_any_arrangement_and_the_others_stay() {
        let third = (3, 2, 1920, 300, 1080, 1920);
        let clone = (2, 0, 0, 0, 1920, 1080);
        for (owners, x, y) in [
            (&[PANEL][..], 1920, 0),
            (&[PANEL, EXTERNAL], 1920, 0),
            (&[EXTERNAL, PANEL, third], 3000, 300),
            (&[PANEL, clone], 1920, 0),
            (&[PANEL, clone, third], 3000, 300),
        ] {
            let mut before = layout(owners);
            before.paths[0].targetInfo.rotation = DISPLAYCONFIG_ROTATION_ROTATE180;
            before.paths[0].targetInfo.refreshRate = DISPLAYCONFIG_RATIONAL {
                Numerator: 59_997,
                Denominator: 1000,
            };
            let mut d = fake(&before);
            d.extended = before.clone();
            attach(&mut d, &before, M60, vdd).unwrap();
            let on = monitors(&d.now);
            assert_eq!(on[..owners.len()], *owners);
            assert_eq!(on[owners.len()..], [(VDD, 4, x, y, 2960, 1848)]);
            assert!(d.now.same_others_with(&before, vdd), "rate and rotation");
            assert_eq!(d.adds, [EXACT], "Windows may not change anything");
            assert!(d.presets.is_empty(), "no Win+P preset");
            remove_on(&mut d, &Snapshot::new(Preset::PanelOnly, ""), vdd).unwrap();
            assert!(d.now.same(&before), "as before");
        }
    }

    #[test]
    fn a_copy_becomes_its_own_screen_and_the_others_keep_their_places() {
        // The panel runs in the copy's mode, and Windows moves the external monitor.
        let before = layout(&[PANEL, EXTERNAL, (VDD, 0, 0, 0, 1920, 1080)]);
        let mut d = fake(&before);
        d.kept = Some(layout(&[PANEL_OWN, (2, 1, 2960, 0, 1920, 1080)]));
        attach(&mut d, &before, M60, vdd).unwrap();
        assert_eq!(
            monitors(&d.now),
            [PANEL_OWN, EXTERNAL, (VDD, 4, 2960, 0, 2960, 1848)]
        );
        assert!(d.presets.is_empty());
    }

    #[test]
    fn an_output_that_is_taken_or_not_connected_is_not_used() {
        let before = layout(&[PANEL, EXTERNAL]);
        let mut gone = off_path(4);
        gone.paths[0].targetInfo.targetAvailable = false.into();
        for paths in [off_path(EXTERNAL.1), gone.clone(), layout(&[])] {
            let mut d = fake(&before);
            d.paths = paths;
            let e = attach(&mut d, &before, M60, vdd).unwrap_err().to_string();
            assert!(e.contains("Turn one monitor off"), "{e}");
            assert!(d.now.same(&before) && d.adds.is_empty(), "nothing changed");
        }
        let mut d = fake(&before);
        d.paths.paths = [off_path(EXTERNAL.1), gone, off_path(7)]
            .iter()
            .map(|l| l.paths[0])
            .collect();
        attach(&mut d, &before, M60, vdd).unwrap();
        assert_eq!(monitors(&d.now)[2].1, 7, "the free one");
    }

    #[test]
    fn a_refused_addition_changes_nothing_and_says_what_to_do() {
        let copy = (VDD, 0, 0, 0, 1920, 1080);
        for found in [
            &[PANEL][..],
            &[PANEL, EXTERNAL],
            &[PANEL, copy],
            &[PANEL, EXTERNAL, copy],
        ] {
            let before = layout(found);
            let mut d = fake(&before);
            d.refuse_add = 2;
            let e = attach(&mut d, &before, M60, vdd).unwrap_err().to_string();
            assert!(
                e.contains("error 1610") && e.contains("Extend desktop to this display"),
                "{e}"
            );
            assert_eq!(d.adds, ADD.map(|a| a.1));
            // As `create` does after an error.
            assert_eq!(put_back_on(&mut d, &before, vdd), Ok(true));
            assert!(d.now.same(&before));
        }
    }

    #[test]
    fn an_addition_that_changes_the_owners_monitors_does_not_count() {
        let before = layout(&[PANEL, EXTERNAL]);
        let on = (VDD, 4, 1920, 0, 2960, 1848);
        let smaller = (2, 1, -1280, -700, 1280, 720);
        let mut turned = layout(&[PANEL, EXTERNAL, on]);
        turned.paths[1].targetInfo.rotation = DISPLAYCONFIG_ROTATION_ROTATE180;
        for made in [layout(&[PANEL, smaller, on]), layout(&[PANEL, on]), turned] {
            let mut d = fake(&before);
            d.refuse_add = 1;
            d.makes = Some(made);
            let e = attach(&mut d, &before, M60, vdd).unwrap_err().to_string();
            assert!(e.contains("would change your other monitors"), "{e}");
            assert_eq!(put_back_on(&mut d, &before, vdd), Ok(true));
            assert!(d.now.same(&before));
        }
    }

    #[test]
    fn a_new_mode_that_changes_the_owners_monitors_does_not_count_either() {
        let before = layout(&[PANEL, EXTERNAL, (VDD, 4, 1920, 0, 1920, 1200)]);
        let on = (VDD, 4, 1920, 0, 2960, 1848);
        let mut d = fake(&before);
        attach(&mut d, &before, M60, vdd).unwrap();
        assert_eq!(monitors(&d.now), [PANEL, EXTERNAL, on]);
        assert_eq!(d.adds, [EXACT]);

        let smaller = layout(&[PANEL, (2, 1, -1280, -700, 1280, 720), on]);
        for (refused, made, why) in [
            (1, Some(smaller), "would change your other monitors"),
            (2, None, "error 1610"),
        ] {
            let mut d = fake(&before);
            d.refuse_add = refused;
            d.makes = made;
            let e = attach(&mut d, &before, M60, vdd).unwrap_err().to_string();
            assert!(
                e.contains(why) && e.contains("Disconnect this display"),
                "{e}"
            );
            assert_eq!(put_back_on(&mut d, &before, vdd), Ok(true));
            assert!(d.now.same(&before));
        }
    }

    /// #192: the owner turned the virtual monitor in an earlier session, and has a portrait one.
    #[test]
    fn the_virtual_monitor_comes_up_unrotated_and_the_others_keep_their_rotation() {
        let turned = |l: &Layout, id| {
            let p = l.paths.iter().find(|p| p.targetInfo.id == id);
            p.expect("on").targetInfo.rotation
        };
        let portrait = (2, 1, -1080, 0, 1080, 1920);
        let mut found = layout(&[PANEL, portrait, (VDD, 0, 0, 0, 1920, 1080)]);
        found.paths[1].targetInfo.rotation = DISPLAYCONFIG_ROTATION_ROTATE90;
        // As Windows extends it: the portrait monitor moved, the virtual one turned.
        let moved = (2, 1, 1920, 0, 1080, 1920);
        let mut windows = layout(&[PANEL, moved, (VDD, 4, 3000, 0, 1848, 2960)]);
        windows.paths[1].targetInfo.rotation = DISPLAYCONFIG_ROTATION_ROTATE90;
        for r in [
            DISPLAYCONFIG_ROTATION_ROTATE90,
            DISPLAYCONFIG_ROTATION_ROTATE180,
            DISPLAYCONFIG_ROTATION_ROTATE270,
        ] {
            windows.paths[2].targetInfo.rotation = r;
            let was = windows.source(&windows.paths[2]);
            let others = windows.keep(|p| !vdd(p));
            let on = others.with(windows.paths[2], was, M60).unwrap();
            assert_eq!(turned(&on, VDD), DISPLAYCONFIG_ROTATION_IDENTITY);
            assert_eq!(monitors(&on)[2], (VDD, 4, 3000, 0, 2960, 1848));
            assert_eq!(turned(&on, 2), DISPLAYCONFIG_ROTATION_ROTATE90);

            for (what, off, _) in on.off_requests(vdd) {
                assert_eq!(turned(&off, 2), DISPLAYCONFIG_ROTATION_ROTATE90, "{what}");
            }
            let mut d = fake(&on);
            let mut before = Snapshot::new(Preset::PanelOnly, "");
            before.places = found.places(vdd);
            remove_on(&mut d, &before, vdd).unwrap();
            assert_eq!(monitors(&d.now), [PANEL, portrait], "moved back");
            assert_eq!(turned(&d.now, 2), DISPLAYCONFIG_ROTATION_ROTATE90);
            let mut d = fake(&on);
            assert_eq!(put_back_on(&mut d, &found, vdd), Ok(true));
            assert_eq!(turned(&d.now, 2), DISPLAYCONFIG_ROTATION_ROTATE90);
        }
    }

    /// #192: upside down, it already has the wanted size.
    #[test]
    fn a_virtual_monitor_that_is_turned_is_not_ready() {
        let mut on = layout(&[PANEL, (VDD, 4, 1920, 0, 2960, 1848)]);
        on.paths[1].targetInfo.rotation = DISPLAYCONFIG_ROTATION_IDENTITY;
        assert!(on.upright(vdd));
        on.paths[1].targetInfo.rotation = DISPLAYCONFIG_ROTATION_ROTATE180;
        assert!(!on.upright(vdd));
    }

    #[test]
    fn places_of_another_set_of_monitors_or_that_overlap_are_not_used() {
        let now = layout(&[PANEL, (2, 1, 1920, 0, 1920, 1080)]);
        let there = [(1, 0, 0), (2, -1920, -900)];
        assert_eq!(
            monitors(&now.moved_to(&there).unwrap()),
            [PANEL, EXTERNAL],
            "same monitors"
        );
        for (places, why) in [
            (&[][..], "nothing known"),
            (&[(1, 0, 0)], "one was plugged in"),
            (&[(1, 0, 0), (2, -1920, -900), (3, 1920, 0)], "one is gone"),
            (&[(1, 0, 0), (3, -1920, -900)], "another one"),
            (&[(1, 0, 0), (2, 1919, 0)], "they would overlap"),
            (&[(1, 0, 0), (2, 1920, 0)], "already there"),
        ] {
            assert!(now.moved_to(places).is_none(), "{why}");
        }
        // Two graphics cards can number their monitors alike: no telling which is which.
        let twins = layout(&[PANEL, (1, 1, 1920, 0, 1920, 1080)]);
        assert!(twins.moved_to(&[(1, -1920, 0), (1, 0, 0)]).is_none());
    }

    #[test]
    fn places_that_would_leave_a_gap_are_not_used() {
        let hd = |id, x, y| (id, id, x, y, 1920, 1080);
        // Dragged to the far side of the virtual monitor, 2960 pixels wide, which is now off.
        let now = layout(&[hd(1, 0, 0), hd(2, 1920, 0)]);
        assert!(now.moved_to(&[(1, 0, 0), (2, 4880, 0)]).is_none());
        assert!(
            now.moved_to(&[(1, 0, 0), (2, 1920, 1080)]).is_none(),
            "a corner"
        );
        // The panel had 1920 pixels when the other one was put beside it.
        let shrunk = layout(&[(1, 1, 0, 0, 1280, 720), hd(2, -1920, 0)]);
        assert!(shrunk.moved_to(&[(1, 0, 0), (2, 1920, 0)]).is_none());
        // The last of a chain need not touch the panel, but a second group must not exist.
        let four = layout(&[hd(1, 0, 0), hd(2, 1920, 0), hd(3, 0, 1080), hd(4, 0, 2160)]);
        let chain = [(1, 0, 0), (2, 1920, 0), (3, 3840, 0), (4, 3840, 1080)];
        assert_eq!(four.moved_to(&chain).unwrap().places(vdd), chain);
        let pairs = [(1, 0, 0), (2, 1920, 0), (3, 4880, 0), (4, 6800, 0)];
        assert!(four.moved_to(&pairs).is_none());
    }

    #[test]
    fn removing_goes_back_to_how_the_monitor_was() {
        let dup = layout(&[PANEL, (VDD, 0, 0, 0, 1920, 1080)]);
        let ext = layout(&[PANEL_OWN, (VDD, 4, 2960, 0, 2960, 1848)]);
        let known = |l: &Layout| Snapshot {
            preset: l.preset_with(vdd),
            layout: l.text(),
            only: false,
            places: l.places(vdd),
            exact: Some(l.clone()),
        };
        let remove = |d: &mut Fake, before: &Snapshot| remove_on(d, before, vdd);

        // In the process that saw it: exactly.
        let mut d = fake(&ext);
        remove(&mut d, &known(&dup)).unwrap();
        assert!(d.now.same(&dup));
        assert_eq!(d.presets, [Preset::Duplicate], "the kind first");

        // In the next one: the same kind of layout.
        let crashed = |p| Snapshot::new(p, "");
        let mut d = fake(&ext);
        remove(&mut d, &crashed(Preset::Duplicate)).unwrap();
        assert_eq!(d.now.preset_with(vdd), Preset::Duplicate);
        remove(&mut d, &crashed(Preset::Duplicate)).unwrap();
        assert_eq!(
            d.presets,
            [Preset::Duplicate],
            "nothing to do the second time"
        );
        let mut d = fake(&ext);
        remove(&mut d, &crashed(Preset::Extend)).unwrap();
        assert!(d.now.same(&ext), "left on");
        remove(&mut d, &crashed(Preset::PanelOnly)).unwrap();
        assert!(d.now.find(vdd).is_none());

        // No duplicate possible, or it would also duplicate a third monitor: off.
        let mut d = fake(&ext);
        d.refuse = vec![Preset::Duplicate];
        remove(&mut d, &crashed(Preset::Duplicate)).unwrap();
        assert!(d.now.find(vdd).is_none());
        let third = (3, 1, -800, 0, 800, 600);
        let mut d = fake(&layout(&[PANEL, (VDD, 4, 1920, 0, 2960, 1848), third]));
        remove(&mut d, &known(&dup)).unwrap();
        assert!(d.presets.is_empty());
        assert_eq!(monitors(&d.now), [PANEL, third]);
    }

    #[test]
    fn the_layout_text_tells_desktops_apart_and_ignores_the_adapter() {
        let ext = layout(&[PANEL, (VDD, 4, 1920, 0, 2960, 1848)]);
        assert_eq!(ext.text(), "100:2960x1848+1920+0@0 1:1920x1080+0+0@0");
        let mut restarted = ext.clone();
        for p in &mut restarted.paths {
            p.targetInfo.adapterId.LowPart += 1000;
        }
        assert_eq!(restarted.text(), ext.text());
        let moved = layout(&[PANEL, (VDD, 4, -2960, 0, 2960, 1848)]);
        assert_ne!(moved.text(), ext.text());
        let mut slower = ext.clone();
        slower.paths[1].targetInfo.refreshRate = DISPLAYCONFIG_RATIONAL {
            Numerator: 60,
            Denominator: 1,
        };
        assert_ne!(slower.text(), ext.text());
    }

    #[test]
    fn putting_back_survives_failed_reads_and_refusals() {
        let dup = layout(&[PANEL, (VDD, 0, 0, 0, 1920, 1080)]);
        let ext = layout(&[PANEL, (VDD, 4, 1920, 0, 2960, 1848)]);
        assert_eq!(dup.preset_with(vdd), Preset::Duplicate);

        let mut d = fake(&ext);
        d.bad_reads = 2;
        assert_eq!(put_back_on(&mut d, &dup, vdd), Ok(true));
        assert!(d.presets.is_empty(), "a failed read is only retried");

        // The duplicate's path exists only while duplicated: preset first, then exact.
        let mut d = fake(&ext);
        d.needs_duplicate = true;
        assert_eq!(put_back_on(&mut d, &dup, vdd), Ok(true));
        assert_eq!(d.presets, [Preset::Duplicate]);
        assert!(d.now.same(&dup));

        let mut d = fake(&ext);
        d.refuse_apply = true;
        assert_eq!(put_back_on(&mut d, &dup, vdd), Ok(false), "only close");
        assert_eq!(d.now.preset_with(vdd), Preset::Duplicate);

        let mut d = fake(&ext);
        d.refuse_apply = true;
        d.refuse = vec![Preset::Duplicate];
        assert_eq!(put_back_on(&mut d, &dup, vdd), Ok(false));
        assert_eq!(d.presets, [Preset::Duplicate, Preset::Duplicate]);
        assert_eq!(monitors(&d.now), [PANEL], "the owner's alone");
    }

    #[test]
    fn the_last_resort_never_turns_an_external_monitor_off() {
        let on = (VDD, 4, 1920, 0, 2960, 1848);
        let refusing = |now: &Layout| {
            let mut d = fake(now);
            d.refuse_apply = true;
            d.refuse = vec![Preset::Duplicate, Preset::Extend];
            d.refuse_off = usize::MAX;
            d
        };
        // Only the panel can be lost, or no real monitor is on: "PC screen only" gives a screen.
        for now in [&[PANEL, on][..], &[(VDD, 4, 0, 0, 2960, 1848)]] {
            let mut d = refusing(&layout(now));
            assert_eq!(put_back_on(&mut d, &layout(&[PANEL]), vdd), Ok(false));
            assert_eq!(d.presets, [Preset::PanelOnly]);
            d = refusing(&layout(now));
            d.refuse.push(Preset::PanelOnly);
            assert!(put_back_on(&mut d, &layout(&[PANEL]), vdd).is_err());
        }
        for found in [
            &[PANEL, EXTERNAL][..],
            &[EXTERNAL],
            &[PANEL, EXTERNAL, (VDD, 0, 0, 0, 1920, 1080)],
        ] {
            let mut now: Vec<_> = found.iter().copied().filter(|m| m.0 != VDD).collect();
            now.push(on);
            let mut d = refusing(&layout(&now));
            assert!(put_back_on(&mut d, &layout(found), vdd).is_err());
            assert!(!d.presets.contains(&Preset::PanelOnly));
            assert_eq!(monitors(&d.now), now, "all still on");
        }
    }

    #[test]
    fn a_panel_is_built_in_whichever_way_the_pc_reports_it() {
        let mut p = layout(&[PANEL]).paths[0];
        // DISPLAYCONFIG_VIDEO_OUTPUT_TECHNOLOGY: internal, embedded DisplayPort, embedded UDI;
        // then VGA, HDMI, and the external DisplayPort and UDI.
        for (value, own) in [
            (i32::MIN, true),
            (11, true),
            (13, true),
            (0, false),
            (5, false),
            (10, false),
            (12, false),
        ] {
            p.targetInfo.outputTechnology.0 = value;
            assert_eq!(built_in(&p), own, "{value}");
        }
    }

    /// What the spike checks after the create and after the removal.
    #[test]
    fn a_monitor_that_changed_place_size_rate_or_rotation_was_not_kept() {
        let start = layout(&[PANEL, EXTERNAL]);
        let on = layout(&[PANEL, EXTERNAL, (VDD, 4, 1920, 0, 2960, 1848)]);
        assert_eq!(start.others_kept_with(&on, vdd), Some(true));
        assert_eq!(on.others_kept_with(&start, vdd), Some(true));
        let mut slower = start.clone();
        slower.paths[1].targetInfo.refreshRate = DISPLAYCONFIG_RATIONAL {
            Numerator: 30,
            Denominator: 1,
        };
        let mut turned = start.clone();
        turned.paths[1].targetInfo.rotation = DISPLAYCONFIG_ROTATION_ROTATE180;
        for (now, what) in [
            (layout(&[PANEL, (2, 1, -1280, -700, 1280, 720)]), "size"),
            (layout(&[PANEL, (2, 1, 1920, 0, 1920, 1080)]), "place"),
            (layout(&[PANEL]), "off"),
            (slower, "rate"),
            (turned, "rotation"),
        ] {
            assert_eq!(start.others_kept_with(&now, vdd), Some(false), "{what}");
        }
        let copy = layout(&[PANEL, (VDD, 0, 0, 0, 1920, 1080)]);
        assert_eq!(copy.others_kept_with(&layout(&[PANEL_OWN]), vdd), None);
    }

    #[test]
    fn putting_back_sets_the_kind_of_layout_first() {
        let dup = layout(&[PANEL, (VDD, 0, 0, 0, 1920, 1080)]);
        let ext = layout(&[PANEL, (VDD, 4, 1920, 0, 2960, 1848)]);
        let mut d = fake(&ext);
        assert_eq!(put_back_on(&mut d, &dup, vdd), Ok(true));
        assert_eq!(d.presets, [Preset::Duplicate], "then the exact layout");
        assert!(d.now.same(&dup));
        assert_eq!(put_back_on(&mut d, &dup, vdd), Ok(true));
        assert_eq!(d.presets.len(), 1, "nothing to set when the kind is right");
    }

    #[test]
    fn with_two_other_monitors_the_duplicate_preset_is_never_used() {
        let external = (2, 1, 1920, 0, 800, 600);
        let found = layout(&[PANEL, external, (VDD, 0, 0, 0, 1920, 1080)]);
        assert_eq!(found.preset_with(vdd), Preset::Duplicate);
        let ext = layout(&[PANEL, external, (VDD, 4, 2720, 0, 2960, 1848)]);
        let mut d = fake(&ext);
        assert_eq!(put_back_on(&mut d, &found, vdd), Ok(true));
        assert!(d.presets.is_empty(), "the exact layout only");

        // Refused: the virtual monitor goes off, the owner's two stay as they are.
        let mut d = fake(&ext);
        d.refuse_apply = true;
        assert_eq!(put_back_on(&mut d, &found, vdd), Ok(false));
        assert!(d.presets.is_empty());
        assert_eq!(monitors(&d.now), [PANEL, external]);
    }

    #[test]
    fn putting_back_a_layout_without_the_monitor_takes_it_off() {
        let mut d = fake(&layout(&[PANEL, (VDD, 4, 1920, 0, 2960, 1848)]));
        d.refuse_apply = true;
        assert_eq!(put_back_on(&mut d, &layout(&[PANEL]), vdd), Ok(true));
        assert!(
            d.presets.is_empty(),
            "no Win+P preset: it could drop a screen"
        );
    }

    #[test]
    fn one_program_at_a_time_may_change_the_displays() {
        let name = format!(r"Local\vetro-test-{}", std::process::id());
        let (first, mine) = DisplayLock::open(&name).unwrap();
        assert!(mine);
        let (shared, mine) = DisplayLock::open(&name).unwrap();
        assert!(!mine, "held");
        drop(first);
        assert!(!DisplayLock::open(&name).unwrap().1, "held by the child");
        drop(shared);
        assert!(DisplayLock::open(&name).unwrap().1, "free again");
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
