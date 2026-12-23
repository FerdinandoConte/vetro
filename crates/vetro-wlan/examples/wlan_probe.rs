//! Checks for #154. Prints times, event kinds and on/off only: no network name or address.
//!
//! - `wlan_probe scans <seconds>`: when Windows finishes a Wi-Fi scan, on any adapter. Read only: it
//!   registers for notifications and never asks for a scan.
//! - `wlan_probe revert <adapter GUID> [background-scan]`: **changes the adapter's mode for a few
//!   seconds**, so the PC's owner starts it. It requests media streaming mode, or background scan
//!   off, and checks that the mode ends when the request is taken back, when its handle is closed,
//!   and when its process is killed. The last line is `PASS`, `FAIL` or `INCONCLUSIVE`; the exit
//!   code is 0 only for `PASS`.
#[cfg(windows)]
fn main() {
    probe::main();
}

#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
mod probe {
    use std::ffi::c_void;
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};
    use std::thread::sleep;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};
    use vetro_wlan::{Mode, Request, Wlan};
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::NetworkManagement::WiFi::{
        L2_NOTIFICATION_DATA, WLAN_NOTIFICATION_SOURCE_ACM, WlanCloseHandle, WlanOpenHandle,
        WlanRegisterNotification, wlan_notification_acm_scan_complete,
        wlan_notification_acm_scan_fail, wlan_notification_acm_scan_list_refresh,
    };

    fn log(what: &str) {
        let t = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let s = t.as_secs() % 86_400;
        println!(
            "{:02}:{:02}:{:02}.{:03} UTC {what}",
            s / 3600,
            s / 60 % 60,
            s % 60,
            t.subsec_millis()
        );
    }

    unsafe extern "system" fn on_event(data: *mut L2_NOTIFICATION_DATA, _: *mut c_void) {
        // SAFETY: Windows passes a valid notification for the length of the call.
        let code = unsafe { (*data).NotificationCode } as i32;
        if code == wlan_notification_acm_scan_complete.0 {
            log("scan complete");
        } else if code == wlan_notification_acm_scan_fail.0 {
            log("scan failed");
        } else if code == wlan_notification_acm_scan_list_refresh.0 {
            log("scan list refreshed");
        }
    }

    fn scans(seconds: u64) {
        let (mut version, mut handle) = (0, HANDLE::default());
        // SAFETY: both results point to live variables.
        assert_eq!(
            unsafe { WlanOpenHandle(2, None, &mut version, &mut handle) },
            0
        );
        // SAFETY: an open handle and a callback that uses no context.
        let code = unsafe {
            WlanRegisterNotification(
                handle,
                WLAN_NOTIFICATION_SOURCE_ACM,
                false,
                Some(on_event),
                None,
                None,
                None,
            )
        };
        assert_eq!(code, 0, "WlanRegisterNotification");
        log("listening");
        sleep(Duration::from_secs(seconds));
        log("end");
        // SAFETY: open, closed once; this also ends the notifications.
        unsafe { WlanCloseHandle(handle, None) };
    }

    fn revert(adapter: &str, mode: Mode) -> windows::core::Result<&'static str> {
        let watch = Wlan::open(adapter)?;
        let show = |what: &str| {
            let on = watch.is_on(mode)?;
            log(&format!("{what}: {}", if on { "on" } else { "off" }));
            windows::core::Result::Ok(on)
        };
        if show("before")? {
            return Ok("INCONCLUSIVE: another program already requests the mode");
        }

        let request = Request::start(mode, adapter)?;
        let on = show("requested")?;
        drop(request);
        let taken_back = !show("taken back")?;

        let bare = Wlan::open(adapter)?;
        bare.request(mode, true)?;
        let on_again = show("requested again")?;
        drop(bare); // closes the handle only
        sleep(Duration::from_millis(500));
        let closed = !show("handle closed")?;

        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["hold", adapter])
            .args((mode == Mode::NoBackgroundScan).then_some("background-scan"))
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        let out = child.stdout.take().unwrap();
        BufReader::new(out).read_line(&mut line).unwrap();
        let on_there = show("requested by another process");
        // Before looking at the result, so an error leaves no process with the request.
        child.kill().unwrap();
        child.wait().unwrap();
        let on_there = on_there?;
        sleep(Duration::from_millis(500));
        let killed = !show("that process killed")?;

        Ok(if !(on && on_again && on_there) {
            "INCONCLUSIVE: the driver did not report the mode as on"
        } else if taken_back && closed && killed {
            "PASS"
        } else {
            "FAIL: a request outlived its client. If the last state is on, reconnect the Wi-Fi to end it"
        })
    }

    pub fn main() {
        let mut args: Vec<String> = std::env::args().skip(1).collect();
        let mode = match args.pop_if(|a| a == "background-scan") {
            Some(_) => Mode::NoBackgroundScan,
            None => Mode::MediaStreaming,
        };
        match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
            ["scans", seconds] => scans(seconds.parse().unwrap()),
            ["revert", adapter] => {
                let verdict = revert(adapter, mode).unwrap_or_else(|e| {
                    log(&format!("Windows refused: {e}"));
                    "INCONCLUSIVE: see the error above"
                });
                println!("{verdict}");
                if verdict != "PASS" {
                    std::process::exit(1);
                }
            }
            ["hold", adapter] => {
                let _request = Request::start(mode, adapter).unwrap();
                println!("on");
                sleep(Duration::from_secs(60));
            }
            _ => eprintln!("wlan_probe scans <seconds> | revert <adapter GUID> [background-scan]"),
        }
    }
}
