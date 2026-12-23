# Troubleshooting

Problems you can meet while using Vetro (milestone M1), with the message the tablet shows and what to do. For the install steps see the [README](../README.md); the owner's plain-Italian guide is [docs/it/GUIDA.md](it/GUIDA.md).

The PC side has a window to look at: **Vetro** (the tray). Its **Status** tab says why the engine stopped or refused a session. Open it before anything else when the tablet shows an error that mentions the PC.

## Windows firewall prompt

The first time the engine runs (and again for every copy of it started from a new folder), Windows asks whether it may use the network.

1. **Before answering**, make sure your Wi-Fi is a **Private** network: Settings, Network & internet, Wi-Fi, your network, **Network profile type: Private**. Windows often marks a new network as Public, and then the firewall blocks the tablet.
2. In the prompt, tick **Private networks** only and clear **Public networks**, then press **Allow access**. The tablet then reaches the PC at home, but not on café, train or campus networks.
3. If you closed the prompt or pressed Cancel, Windows blocks that copy of the engine and the tablet shows "Connection failed". Open Windows Security, Firewall & network protection, **Allow an app through firewall**, press **Change settings** (administrator prompt), find `vetro-engine` and tick **Private** only. If it is not listed, start the engine again and answer the prompt.
4. USB tethering is different: Windows makes the cable a new Public network at every tethering session, so the cable gets its own firewall rule instead (engine only, UDP only, Public only, the tethering adapter only, local subnet only), created once by the owner (GUIDA section 14 quater, [ADR-0023](adr/0023-tethering-firewall-rule.md)). A `-Transport usb` HIL run prints the exact line when the rule is missing.

## The Status tab says "Engine stopped"

The installed Vetro window starts the engine by itself, and again if it crashes. The line under "Engine stopped" says what is going on:

- **"Vetro is starting the engine"** or **"... is starting it again"**: wait. An engine that always fails is started 5 times in about a minute.
- **"Vetro started the engine 5 times and it did not stay on: ..."**: fix the reason it names, then quit Vetro from its tray icon (right click, **Quit tray**) and open it again. The usual reasons:
  - **the Virtual Display Driver is not installed or is disabled**: see "The PC is not ready for this tablet" below.
  - **only one usage of each socket address** (in the language of your Windows): another program, often a Vetro engine started from a terminal, uses port 47800. Close it.
  - **`paired.json`: ... fix or delete it**: the list of paired tablets is damaged. Delete that file and pair again.
  - **it gave no reason (exit code: ...)**: the engine crashed. Open an issue with that code.
- **"Start the Vetro engine; this window connects by itself"**: the engine was closed on purpose (Ctrl+C in its window), or this is a development build. Start it, or quit Vetro and open it again.

To keep the engine off, quit Vetro from its tray icon first and then end `vetro-engine` in Task Manager. The other way round, Vetro starts it again.

If the engine crashed while the tablet was connected, the virtual monitor can stay on the desktop until the engine is back, and the engine then removes it. If it cannot start, open **Settings**, **System**, **Display**, select the virtual monitor and choose **Disconnect this display**. **Win+P**, **PC screen only** does it too, but it also turns off an external monitor.

## The tablet shows "Connection failed"

Full text: "Connection failed. Check the Wi-Fi, the address and that the PC engine is running." The tablet could not reach the engine, or lost it. Check in this order:

1. **The engine is running** on the PC (the tray icon is blue or green; grey means the engine is off). Start it again if you closed it.
2. **Same network:** tablet and PC are on the same Wi-Fi, not a guest network, and not a router that isolates devices from each other.
3. **The PC's network is Private** (see the firewall section). On the tablet's home screen, **No PC found** means the same.
4. **The firewall did not block the engine** (see above).
5. **The engine was stopped** with Ctrl+C during the session. Start it and connect again.
6. **A wrong address** (manual entry or an old pairing): pair again by scanning the QR from the tray.

If you start the engine from two different places (your own terminal and another app), each can have its own identity and paired list, and the tablet sees two different PCs. Always start it from the same place.

## The tablet shows "Connection lost: reconnecting..."

Full text: "Connection lost: reconnecting... Check the Wi-Fi and that the PC engine is running." The tablet stopped hearing the PC during a session: its Wi-Fi went off, the PC went to sleep, or the engine was killed. **You do not need to do anything on the tablet:** it keeps trying, and the picture comes back a few seconds after the network (or the engine) does. Going back stops it. After 5 minutes without a picture the tablet's screen may turn off, after your tablet's own screen timeout, and the retries stop with it: when you turn the screen on again Vetro connects once more, and if the PC is still off it shows "Connection failed". If another tablet connected to the PC meanwhile, the returning one takes its place. If it does not come back although both are on the same network, the PC may have a new address: go back and connect again.

## The tablet shows "Not paired"

The pairing code was wrong, already used or older than 5 minutes. Show a new code in the tray (**Pair**, **Show pairing code**) and scan it again. If the tablet was paired before and the PC lost its list (the file `paired.json`), pair again.

## The tablet shows "PC error"

Full text: "PC error: the PC could not start or keep the stream. Open Vetro on the PC to see why, then connect again."

- **"PC error: reconnecting..."**: the PC had a problem with the video and the tablet is reconnecting by itself. Wait a few seconds.
- **"PC error" without "reconnecting"**: the PC could not start or continue the video even after several tries. Read the reason in the **Status** tab of the Vetro window on the PC, then go back on the tablet and connect again. If it happens again, open an issue and include that reason.

## The tablet shows "The PC is not ready for this tablet"

Full text: "The PC is not ready for this tablet: its virtual monitor is missing or does not offer this screen mode. Look at Vetro on the PC to fix it, then connect again."

The PC refused the session with close code 5, which means retrying cannot work, so **the tablet does not retry**. The cause is on the PC:

- **The virtual monitor driver is not installed or is switched off.** Run `powershell -NoProfile -ExecutionPolicy Bypass -File tools\vdd-admin.ps1` to see what is there. Installing it needs an administrator PowerShell: the same command with ` -Apply`.
- **The driver does not offer the tablet's screen mode.** The default modes are 2960×1848 at 60 and 120 Hz (the reference tablet). For another tablet, run `-Apply -Mode <width>x<height>@<hz>` (for example `-Mode 2560x1600@120`) as administrator.
- **The driver was restarting** (for example after a crash of its host process). Wait a moment and connect again.

The Status tab in the Vetro window names the exact reason. Details: [ADR-0021](adr/0021-vdd-control-through-windows.md).

## Play Protect asks to upload the app

Vetro's APK is installed by hand (sideloaded) and is signed with a development key, so Google Play Protect may show "App scan recommended" or ask to **send the app for scanning**. This is Android's normal reaction to an app that does not come from the Play Store.

- You can choose **Don't send** (or the equivalent button of your Android version) and then **Install anyway** (under **More details**). Uploading is optional: nothing in the app needs it. If you do send it, Google gets a copy of the APK, which contains no keys or pairing data.
- Only install an APK you built yourself or downloaded from this repository's own CI runs or releases, checked against the `SHA256SUMS.txt` of the release when it has one.
- Unsigned or debug builds go away when signed releases exist ([#29](https://github.com/FerdinandoConte/vetro/issues/29)). A reinstall over an APK signed with another key fails with `INSTALL_FAILED_UPDATE_INCOMPATIBLE`: uninstall the old app first (`adb uninstall dev.vetro.app`), which also erases its pairings.

## The picture is stretched or has the wrong shape

Vetro keeps the stream's shape and centres it on black bars, whatever the window's shape (fixed in [#96](https://github.com/FerdinandoConte/vetro/pull/96); the check on a real tablet is the open issue [#86](https://github.com/FerdinandoConte/vetro/issues/86)).

- A stretched picture means an **old APK**: install the current one (README, step 4).
- On Samsung tablets in a desktop-style window, make the app **full screen** (maximise the window) and hold the tablet in **landscape**.
- If you still see a stretched picture on the current APK, report it on #86 with the window mode (landscape, portrait or free window) and a screenshot.
- Touch lands correctly because it uses the same picture rectangle; touches on the black bars do nothing on purpose.

## The screen turns off

- **The tablet's screen:** while the PC's picture is there, Vetro asks Android to keep the screen on, and it lets go after 5 minutes without a picture. If the screen turns off during a stream, the app was no longer in front (another app, the app switcher, a power button press, a window in free-form mode behind another one), or a battery saver forced it off. A session ends when the app leaves the foreground, so bring Vetro back to the front and connect again.
- **The PC's screen or the PC itself goes to sleep:** Windows follows its own power plan and Vetro does not keep the PC awake yet. When the PC sleeps, the stream stops and the tablet shows "Connection lost: reconnecting..." until the PC wakes up. On AC power set Settings, System, Power, **Screen and sleep** to **Never** (at least while you use the tablet).
- **Laptop lid:** by default closing the lid puts the PC to sleep. To keep working on the tablet with the lid closed, set Control Panel, Power Options, **Choose what closing the lid does**, **When plugged in: Do nothing**. With the lid closed the virtual monitor can be the only screen. When you open the lid again and the laptop screen stays black, press **Win+P** and choose **PC screen only** (with an external monitor on, turn the laptop screen on in **Settings**, **System**, **Display** instead, because this choice turns the external one off).
- **The laptop panel stays black after the stream:** with an external monitor on, turn the virtual monitor off there: in **Settings**, **System**, **Display**, select the virtual monitor and choose **Disconnect this display**. With no other screen, press **Win+P** and choose **PC screen only**. The virtual monitor leaves 10 seconds after the tablet disconnects.

## Touch or pen does nothing in some windows

Windows that run as administrator (Task Manager, installers, UAC prompts) ignore injected touch and pen: Windows blocks it (UIPI). This is a known limitation ([ADR-0009](adr/0009-input-injection.md)). Use the PC's mouse for those windows.

For password, PIN and UAC screens the tablet keeps the last picture and shows a banner; this is also on purpose, because Windows does not let programs copy the secure desktop. The picture comes back when you close the prompt.
