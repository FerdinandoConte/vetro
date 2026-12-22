//! Checks for #154. Prints times, event kinds and on/off only: no network name or address.
//!
//! - `wlan_probe scans <adapter GUID> <seconds>`: when Windows finishes a Wi-Fi scan (read only).
//! - `wlan_probe revert <adapter GUID>`: requests media streaming mode and shows whether it ends
//!   when the request is taken back, when its handle is closed, and when its process is killed.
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
    use vetro_wlan::{Streaming, Wlan};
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

    fn scans(adapter: &str, seconds: u64) {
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
        let wlan = Wlan::open(adapter).unwrap();
        let mut last = None;
        for _ in 0..seconds {
            let on = wlan.streaming().ok();
            if on != last {
                log(&format!("media streaming mode: {on:?}"));
                last = on;
            }
            sleep(Duration::from_secs(1));
        }
        log("end");
        // SAFETY: open, closed once; this also ends the notifications.
        unsafe { WlanCloseHandle(handle, None) };
    }

    fn revert(adapter: &str) {
        let watch = Wlan::open(adapter).unwrap();
        let show = |what: &str| log(&format!("{what}: {:?}", watch.streaming()));
        show("before");

        let request = Streaming::start(adapter).unwrap();
        show("requested");
        drop(request);
        show("taken back");

        let bare = Wlan::open(adapter).unwrap();
        bare.request_streaming(true).unwrap();
        show("requested again");
        drop(bare); // closes the handle only
        sleep(Duration::from_millis(500));
        show("handle closed");

        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["hold", adapter])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        let out = child.stdout.take().unwrap();
        BufReader::new(out).read_line(&mut line).unwrap();
        show("requested by another process");
        child.kill().unwrap();
        child.wait().unwrap();
        sleep(Duration::from_millis(500));
        show("that process killed");
    }

    pub fn main() {
        let args: Vec<String> = std::env::args().skip(1).collect();
        match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
            ["scans", adapter, seconds] => scans(adapter, seconds.parse().unwrap()),
            ["revert", adapter] => revert(adapter),
            ["hold", adapter] => {
                let _request = Streaming::start(adapter).unwrap();
                println!("on");
                sleep(Duration::from_secs(60));
            }
            _ => eprintln!("wlan_probe scans <adapter GUID> <seconds> | revert <adapter GUID>"),
        }
    }
}
