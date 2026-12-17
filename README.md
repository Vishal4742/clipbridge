# ClipBridge

One mouse and one clipboard for a Mac and a Windows PC that sit side by side, joined by a Thunderbolt or USB4 cable. No cloud and no account: everything stays on the cable, encrypted.

Website: https://vishal4742.github.io/clipbridge/

> **Early version.** It runs on the author's MacBook Pro and ASUS TUF. Pairing is still done by hand, and the Windows side looks for a USB4 network adapter, so it won't work out of the box on other computers yet. See [What is missing](#what-is-missing).

- **One mouse for both screens.** Push the Windows mouse past the edge of its screen and it carries on on the Mac.
- **Copied text follows you.** Copy on one computer and a card appears at the edge of the other. One click pastes it.
- **Files and pictures.** Drag a file to the screen edge and drop it on the label. It lands in Downloads on the other computer.
- **Small.** About 24 MB of memory on the Mac while connected, and a program file under 3 MB. No browser engine inside.

Tried on real hardware so far: the mouse, and copied text in both directions. Not yet tried between two computers: dropping a file, and clicking a card on Windows.

## One mouse for both screens

Push the Windows mouse past the edge of the Windows screen and it carries on on the Mac. Push it back past the same side of the Mac to return. Clicks, double clicks, drags, the side buttons and the wheel all work. The laptop's own touchpad works too.

- The Mac stands on the right unless you say otherwise. To change it, right-click the ClipBridge tray icon on Windows and choose **Mac is on the left**.
- The top 40 pixels of that edge don't cross, so you can still close a maximised window.
- A drag stays on the computer where it started.
- If the cable comes out or the Mac stops answering for a second, the mouse goes back to Windows by itself.
- Only the mouse moves across. Each keyboard still types on its own computer.
- While an administrator window such as Task Manager is in front, Windows keeps the mouse to itself.

## Copied text shows up on the other computer

Copy text on one computer and a card with its first line appears at the edge of the other screen for a few seconds. Click the card and the text is pasted into the app you are in. 
- The card never takes the keyboard away from the app you are typing in.
- Nothing touches the other computer's own clipboard. After a click it holds what it held before.
- Ignore a card and it goes away. The last five stay available under **Show copied items** in the ClipBridge menu on either computer.
- Anything a password manager marks as private is never shared.
- Untick **Share what I copy** in the same menu to stop sharing, for example while one screen is on a projector. It is on again the next time ClipBridge starts.

## Files and pictures

Drag a file to the edge of the screen that faces the other computer. A label appears there: **Drop to send to your Mac** on Windows, **Drop to send to Windows** on the Mac. Let go on the label and the file lands in the other computer's Downloads folder, which opens with the file selected.

- Several files can go in one drop. Folders are skipped.
- A file is never replaced: a second `photo.png` becomes `photo (2).png`.
- On the Mac, a picture dragged straight out of a web page works too. On Windows, save the picture first.
- If the cable comes out halfway, the unfinished file is removed.

## The bridge shortcuts

Regular ⌘C, ⌘V, Ctrl+C and Ctrl+V still work on their own computer as always. These shortcuts copy the selected text to the other computer and paste the newest shared text, without the mouse.

| Computer | Copy to bridge | Paste from bridge |
| --- | --- | --- |
| Mac | Control + Option + C | Control + Option + V |
| Windows | Ctrl + Alt + C | Ctrl + Alt + V |
| Windows if either shortcut is taken | Ctrl + Alt + Shift + C | Ctrl + Alt + Shift + V |

ClipBridge tries the first Windows pair each time it starts. The Windows tray menu and the Mac window show which keys are in use.

## Getting started

1. Build both apps and pair the two computers once. See [Build and pairing](#build-and-pairing).
2. Connect the Thunderbolt or USB4 cable and open ClipBridge on both computers.
3. On the Mac, click **Enable Shortcuts** if it is shown, and turn on ClipBridge in [System Settings → Privacy & Security → Accessibility](https://support.apple.com/guide/mac-help/allow-accessibility-apps-to-access-your-mac-mh43185/mac). This lets ClipBridge move the pointer and paste into the app in front. Allow local network and paste access if macOS asks.
4. Wait for **Connected over Thunderbolt**.

**Hide Window** and the Mac's red close button keep ClipBridge running. Choose **Quit ClipBridge** on either computer to stop.

Tick **Start at login** in the ClipBridge menu on either computer and it opens by itself the next time you sign in, hidden on the Mac. On the Mac this is a file in `~/Library/LaunchAgents`, on Windows an entry under the current user's `Run` key. Unticking removes it.

## Privacy and limits

- Everything travels over the cable inside TLS 1.3. Each computer checks the other's paired certificate first. There is no server and no history on disk.
- While **Share what I copy** is ticked, every text you copy is offered to the other computer, except items the source app marks as private. Untick it before copying a secret from an app that doesn't mark it.
- Nothing lands on the other computer's own clipboard until you click a card or use the paste shortcut. A paste borrows the clipboard for a moment and then puts back what was there, unless you copied something newer meanwhile.
- On Windows, ClipBridge watches mouse events to know when the pointer reaches the edge. It stores none of them and sends them to the Mac only while the mouse is there. It doesn't watch the keyboard.
- Text up to 1 MiB is shared. Files have no size limit. A clipboard over 32 MiB can't be put back after a paste, so ClipBridge refuses to paste over it.
- Text staged for pasting on Windows is marked for [exclusion from clipboard history and cloud sync](https://learn.microsoft.com/en-us/windows/win32/dataxchg/clipboard-formats#cloud-clipboard-and-clipboard-history-formats). Other clipboard managers may still record it.
- Apps that override standard copy and paste, including some terminals, may not accept a paste.

## If the connection stays on Waiting

- Check that both apps are running and that the cable supports Thunderbolt or USB4 networking. On the Mac, look for Thunderbolt Bridge in Network settings. On Windows, look for the USB4 peer-to-peer network adapter.
- Allow ClipBridge local network access on the Mac.
- Close both apps and open them again. No saved IP address is needed.

## What is missing

- **Easy pairing.** Today it is a script and two files copied by hand.
- **Other hardware.** Windows looks for a USB4 network adapter by name, the Mac for Thunderbolt Bridge. There is no Wi-Fi or Ethernet option.
- **Signed installers.** Unsigned, Windows shows a warning, and macOS forgets the Accessibility permission after every update: remove ClipBridge from the list and add it again.
- **Basics.** A settings window, and updates outside Homebrew.
- **The other direction.** The Mac's trackpad doesn't reach Windows, and keyboards are not shared.
- **More kinds of cards.** Only text becomes a card. Pictures and files don't yet.

## Build and pairing

The Rust source is in `src/`. It needs Rust 1.92 or newer.

- **Mac:** run `./package.sh`. It builds `target/package.noindex/ClipBridge.app` and the Windows icon. It needs `rsvg-convert` and ImageMagick for the icons.
- **Windows:** run `package-windows.ps1` with the Rust GNU toolchain and a GCC that provides `windres`, such as TDM-GCC. Copy `dist/ClipBridge.ico` from the Mac build first. The script builds, scans the result with Defender and installs it for the current user.
- **Tests:** `cargo test`. One more test moves the real pointer, so it only runs when asked: `cargo test real_pointer -- --ignored`.

Pairing: each computer makes its own key with `pair.sh` and OpenSSL, in `~/Library/Application Support/ClipBridge` on the Mac and `%LOCALAPPDATA%\ClipBridge` on Windows. Copy each computer's `public.der` to the other and name it `peer.der`. `private.der` never leaves the computer that made it.

Both programs accept `--check` for a one-shot test of the link. Close the regular apps, start the Mac check, then the Windows check. It uses a private Mac pasteboard and an isolated Windows window station, so it doesn't touch your clipboard.

## Known issues

- Windows Defender once quarantined a unit-test build of this project and reported `Trojan:Win64/GlassWorm!MTB`. The cause is not known. Every release build since then has been scanned by Defender, which found no threats.
- One copied text out of several test copies did not reach the other computer, and it could not be reproduced.

## How it was built

- The shared mouse, the file drops and the copy cards were written by Claude Fable 5.2 in Claude Code on 17 December 2026, during the Claude Code Build Day in Bhopal.
- The copy cards follow an idea from [Edge Drop](https://github.com/Deepender25/Edge-Drop), a clipboard shelf for a single Windows PC. No code was taken from it.

## Licence

MIT. See [LICENSE](LICENSE).
