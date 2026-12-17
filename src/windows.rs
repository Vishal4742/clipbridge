use super::*;
use std::{
    ffi::c_void,
    io,
    mem::{transmute, zeroed},
    ptr::{null, null_mut},
    slice,
    sync::{
        Condvar,
        atomic::{AtomicI32, AtomicIsize, AtomicU64, Ordering},
    },
    time::Instant,
};
use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        NetworkManagement::{IpHelper::*, Ndis::IfOperStatusUp},
        System::{
            Com::{DVASPECT_CONTENT, FORMATETC, STGMEDIUM, TYMED_HGLOBAL},
            DataExchange::*,
            Diagnostics::Debug::MessageBeep,
            LibraryLoader::GetModuleHandleW,
            Memory::*,
            Ole::{
                DROPEFFECT_COPY, DROPEFFECT_NONE, OleDuplicateData, OleInitialize,
                RegisterDragDrop, ReleaseStgMedium,
            },
            Registry::{
                HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW,
                RegSetKeyValueW,
            },
            StationsAndDesktops::*,
            SystemInformation::GetTickCount64,
            Threading::{
                CreateMutexW, GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
                THREAD_PRIORITY_TIME_CRITICAL,
            },
        },
        UI::{
            HiDpi::{
                DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForSystem,
                SetProcessDpiAwarenessContext,
            },
            Input::KeyboardAndMouse::*,
            Shell::*,
            WindowsAndMessaging::*,
        },
    },
    core::{GUID, HRESULT, w},
};

static WINDOW: AtomicIsize = AtomicIsize::new(0);
const UNICODE: u32 = 13;
const FILES: u32 = 15;

pub fn connect() -> Result<TcpStream> {
    let index = unsafe {
        let mut table = null_mut();
        ensure!(GetIfTable2(&mut table) == 0, "cannot read network adapters");
        let rows = slice::from_raw_parts((*table).Table.as_ptr(), (*table).NumEntries as usize);
        let usb4 = rows
            .iter()
            .find(|r| {
                let description = String::from_utf16_lossy(&r.Description);
                let name = description.trim_end_matches('\0');
                // Filter drivers share the adapter prefix but have no usable IPv6 route.
                r.OperStatus == IfOperStatusUp
                    && (name == "USB4(TM) P2P Network Adapter"
                        || name
                            .strip_prefix("USB4(TM) P2P Network Adapter #")
                            .is_some_and(|n| n.parse::<u32>().is_ok()))
            })
            .map(|r| r.InterfaceIndex);
        FreeMibTable(table.cast());
        usb4.ok_or_else(|| anyhow::anyhow!("USB4 not connected"))?
    };
    ensure!(index != 0, "USB4 interface unavailable");
    let udp = UdpSocket::bind("[::]:0")?;
    udp.set_read_timeout(Some(Duration::from_millis(1400)))?;
    udp.send_to(HELLO, SocketAddrV6::new("ff02::1".parse()?, PORT, 0, index))?;
    let addr = discover(&udp, index)?;
    ensure!(addr.port() == PORT, "unexpected service port");
    TcpStream::connect_timeout(&addr.into(), Duration::from_secs(4))
        .map_err(|e| anyhow::anyhow!("connecting to {addr}: {e}"))
}

pub struct Board {
    owner: HWND,
    private: [u32; 3],
    test: bool,
}

pub fn board(test: bool) -> Result<Board> {
    unsafe {
        let owner = if test {
            // Never run the test against the signed-in desktop's clipboard.
            let name = wide(&format!("ClipBridgeCheck{}", std::process::id()));
            let station = CreateWindowStationW(name.as_ptr(), 0, GENERIC_ALL, null());
            ensure!(
                station != 0 && SetProcessWindowStation(station) != 0,
                "private station: {}",
                io::Error::last_os_error()
            );
            let desktop = CreateDesktopW(w!("ClipCheck"), null(), null(), 0, GENERIC_ALL, null());
            ensure!(
                desktop != 0 && SetThreadDesktop(desktop) != 0,
                "private desktop: {}",
                io::Error::last_os_error()
            );
            CreateWindowExW(
                0,
                w!("STATIC"),
                null(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                0,
                0,
                null(),
            )
        } else {
            WINDOW.load(Ordering::Acquire)
        };
        ensure!(owner != 0, "clipboard owner unavailable");
        let private = [
            RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing")),
            RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory")),
            RegisterClipboardFormatW(w!("CanUploadToCloudClipboard")),
        ];
        ensure!(!private.contains(&0), "missing private formats");
        Ok(Board {
            owner,
            private,
            test,
        })
    }
}

struct Guard;
impl Drop for Guard {
    fn drop(&mut self) {
        unsafe {
            CloseClipboard();
        }
    }
}

impl Board {
    fn open(&self) -> Result<Guard> {
        for _ in 0..12 {
            if unsafe { OpenClipboard(self.owner) } != 0 {
                return Ok(Guard);
            }
            thread::sleep(Duration::from_millis(10));
        }
        anyhow::bail!("clipboard busy")
    }

    fn excluded(&self, _lock: &Guard) -> bool {
        unsafe {
            if IsClipboardFormatAvailable(self.private[0]) != 0 {
                return true;
            }
            self.private[1..].iter().any(|&format| {
                if IsClipboardFormatAvailable(format) == 0 {
                    return false;
                }
                let handle = GetClipboardData(format) as HGLOBAL;
                if handle.is_null() || GlobalSize(handle) < 4 {
                    return true;
                }
                let ptr = GlobalLock(handle).cast::<u32>();
                if ptr.is_null() {
                    return true;
                }
                let allowed = ptr.read_unaligned() == 1;
                GlobalUnlock(handle);
                !allowed
            })
        }
    }
}

pub struct SavedFormat(u32, HANDLE);

impl Drop for SavedFormat {
    fn drop(&mut self) {
        if self.1 == 0 {
            return;
        }
        unsafe {
            match self.0 {
                2 | 9 => {
                    DeleteObject(self.1);
                }
                14 => {
                    DeleteEnhMetaFile(self.1);
                }
                _ => {
                    GlobalFree(self.1 as HGLOBAL);
                }
            }
        }
    }
}

impl Clipboard for Board {
    type Backup = Vec<SavedFormat>;

    fn save(&self) -> Result<Self::Backup> {
        let _lock = self.open()?;
        let mut saved = Vec::new();
        unsafe {
            let mut format = 0;
            let mut size = 0;
            loop {
                SetLastError(0);
                format = EnumClipboardFormats(format);
                if format == 0 {
                    ensure!(GetLastError() == 0, "cannot enumerate clipboard");
                    break;
                }
                // Windows synthesizes these legacy formats from Unicode and modern graphics.
                if (matches!(format, 1 | 7) && IsClipboardFormatAvailable(UNICODE) != 0)
                    || (format == 2 && IsClipboardFormatAvailable(8) != 0)
                    || (format == 3 && IsClipboardFormatAvailable(14) != 0)
                {
                    continue;
                }
                ensure!(
                    format != 3 && !(0x80..0xc000).contains(&format),
                    "unsupported clipboard format"
                );
                let data = GetClipboardData(format);
                ensure!(data != 0, "cannot preserve local data");
                if !matches!(format, 2 | 9 | 14) {
                    size += GlobalSize(data as HGLOBAL);
                    ensure!(size <= 32 * LIMIT, "local clipboard too large");
                }
                let copy = OleDuplicateData(data, format as u16, GMEM_MOVEABLE);
                ensure!(copy != 0, "cannot duplicate local format");
                saved.push(SavedFormat(format, copy));
            }
        }
        Ok(saved)
    }

    fn restore(&self, expected: u64, backup: Self::Backup) -> Result<()> {
        let _lock = self.open()?;
        if self.version() != expected {
            return Ok(());
        }
        unsafe {
            ensure!(EmptyClipboard() != 0, "cannot restore clipboard");
            let mut ok = true;
            for mut format in backup {
                if SetClipboardData(format.0, format.1) != 0 {
                    format.1 = 0;
                } else {
                    ok = false;
                }
            }
            ensure!(ok, "not all clipboard formats could be restored");
        }
        Ok(())
    }

    fn version(&self) -> u64 {
        unsafe { GetClipboardSequenceNumber() as u64 }
    }

    fn read(&self) -> Result<String> {
        let lock = self.open()?;
        unsafe {
            if IsClipboardFormatAvailable(UNICODE) == 0
                || IsClipboardFormatAvailable(FILES) != 0
                || self.excluded(&lock)
            {
                return Ok(String::new());
            }
            let handle = GetClipboardData(UNICODE) as HGLOBAL;
            ensure!(!handle.is_null(), "cannot fetch text");
            let len = GlobalSize(handle) / 2;
            if len > 2 * LIMIT + 8 {
                return Ok(String::new());
            }
            let ptr = GlobalLock(handle).cast::<u16>();
            ensure!(!ptr.is_null(), "cannot read text");
            let units = slice::from_raw_parts(ptr, len);
            let end = units.iter().position(|&c| c == 0).unwrap_or(len);
            let text = String::from_utf16(&units[..end]);
            GlobalUnlock(handle);
            Ok(text?.replace("\r\n", "\n"))
        }
    }

    fn write(&self, expected: u64, text: &str) -> Result<u64> {
        let data = wide(&text.replace("\r\n", "\n").replace('\n', "\r\n"));
        let lock = self.open()?;
        if self.version() != expected {
            return Ok(expected);
        }
        unsafe {
            let buf = GlobalAlloc(GMEM_MOVEABLE, data.len() * 2);
            ensure!(!buf.is_null(), "clipboard allocation failed");
            let ptr = GlobalLock(buf).cast::<u16>();
            if ptr.is_null() {
                GlobalFree(buf);
                anyhow::bail!("cannot prepare clipboard");
            }
            ptr.copy_from_nonoverlapping(data.as_ptr(), data.len());
            GlobalUnlock(buf);
            let marker = if self.test {
                null_mut()
            } else {
                GlobalAlloc(GHND, 4)
            };
            if (!self.test && marker.is_null()) || EmptyClipboard() == 0 {
                GlobalFree(buf);
                if !marker.is_null() {
                    GlobalFree(marker);
                }
                anyhow::bail!("cannot prepare clipboard");
            }
            // Set the history and cloud exclusion before publishing any text.
            if !marker.is_null() && SetClipboardData(self.private[0], marker as HANDLE) == 0 {
                GlobalFree(marker);
                GlobalFree(buf);
                anyhow::bail!("cannot exclude clipboard history");
            }
            if SetClipboardData(UNICODE, buf as HANDLE) == 0 {
                GlobalFree(buf);
                anyhow::bail!("cannot set clipboard");
            }
        }
        // Windows can add synthesized formats when the clipboard closes.
        drop(lock);
        let version = self.version();
        ensure!(
            unsafe { GetClipboardOwner() } == self.owner,
            "clipboard owner changed"
        );
        Ok(version)
    }
}

#[test]
fn skips_excluded_text() -> Result<()> {
    let mut board = board(true)?;
    board.test = false;
    board.write(board.version(), "private test value")?;
    assert_eq!(board.read()?, "");
    Ok(())
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

pub fn focus() -> HWND {
    unsafe { GetForegroundWindow() }
}
pub fn beep() {
    unsafe {
        MessageBeep(MB_ICONWARNING);
    }
}

pub fn shortcut(bridge: &Session, action: Action, target: HWND) -> Result<()> {
    let key = if action == Action::Copy { VK_C } else { VK_V };
    wait_release(|| {
        [VK_CONTROL, VK_MENU, VK_SHIFT, key]
            .iter()
            .any(|&key| unsafe { GetAsyncKeyState(key as i32) < 0 })
    })?;
    let board = board(false)?;
    perform(bridge, &board, action, || unsafe {
        ensure!(target != 0 && focus() == target, "focus changed");
        let key_event = |vk, flags| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    dwFlags: flags,
                    ..zeroed()
                },
            },
        };
        let keys = [
            key_event(VK_CONTROL, 0),
            key_event(key, 0),
            key_event(key, KEYEVENTF_KEYUP),
            key_event(VK_CONTROL, KEYEVENTF_KEYUP),
        ];
        ensure!(
            SendInput(4, keys.as_ptr(), size_of::<INPUT>() as i32) == 4,
            "shortcut failed"
        );
        Ok(())
    })
}

static MAC_ON_RIGHT: AtomicBool = AtomicBool::new(true);
static LINKED: AtomicBool = AtomicBool::new(false);
/// The mouse is on the Mac. The Windows pointer waits at the edge of its screen.
static AWAY: AtomicBool = AtomicBool::new(false);
/// When the Mac last answered, in milliseconds since Windows started.
static HEARD: AtomicU64 = AtomicU64::new(0);
/// Mouse events for the Mac, and when the first of them was queued.
static QUEUE: Mutex<(Vec<Event>, Option<Instant>)> = Mutex::new((Vec::new(), None));
static READY: Condvar = Condvar::new();
/// Set when a file is waiting to go, so the link doesn't sit out its pause.
static WAKE: AtomicBool = AtomicBool::new(false);

/// Left, top, width and height of all Windows monitors together.
fn desktop() -> [i32; 4] {
    [
        SM_XVIRTUALSCREEN,
        SM_YVIRTUALSCREEN,
        SM_CXVIRTUALSCREEN,
        SM_CYVIRTUALSCREEN,
    ]
    .map(|metric| unsafe { GetSystemMetrics(metric) })
}

fn tell_mac(event: Event) {
    let mut queue = QUEUE.lock().unwrap();
    if queue.0.is_empty() {
        queue.1 = Some(Instant::now());
    }
    mouse::merge(&mut queue.0, event);
    drop(queue);
    READY.notify_one();
}

/// True when the event is for the Mac and Windows must not act on it. Windows drops hooks that are
/// slow to answer, so this only queues.
unsafe fn relay(message: u32, m: &MSLLHOOKSTRUCT) -> bool {
    if !LINKED.load(Relaxed) {
        return false;
    }
    unsafe {
        // If the Mac goes quiet, the mouse comes straight back to Windows.
        if GetTickCount64().saturating_sub(HEARD.load(Relaxed)) > 1000 {
            if AWAY.swap(false, Relaxed) {
                tell_mac(Event::Leave { y: 0. });
            }
            return false;
        }
        let mut at: POINT = zeroed();
        GetCursorPos(&mut at);
        if !AWAY.load(Relaxed) {
            let tray = WINDOW.load(Ordering::Acquire);
            if message == WM_LBUTTONUP && CATCHING.swap(false, Relaxed) {
                PostMessageW(tray, HIDE_CATCHER, 0, 0);
            }
            if message != WM_MOUSEMOVE {
                return false;
            }
            let right = MAC_ON_RIGHT.load(Relaxed);
            let area = desktop();
            let Some(y) = mouse::crosses(m.pt.x, m.pt.y, area, right) else {
                return false;
            };
            let held = |key: VIRTUAL_KEY| GetAsyncKeyState(key as i32) < 0;
            if held(VK_LBUTTON) || held(VK_RBUTTON) || held(VK_MBUTTON) {
                // A drag stays on Windows. If it carries files, they can be dropped at this edge.
                let moved = (CATCH_Y.swap(m.pt.y, Relaxed) - m.pt.y).abs() > 16;
                if held(VK_LBUTTON) && (!CATCHING.swap(true, Relaxed) || moved) {
                    PostMessageW(tray, SHOW_CATCHER, 0, m.pt.y as LPARAM);
                }
                return false;
            }
            AWAY.store(true, Relaxed);
            // Leaving on the right means arriving at the Mac's left edge.
            tell_mac(Event::Enter { right: !right, y });
            SetCursorPos(
                if right {
                    area[0] + area[2] - 1
                } else {
                    area[0]
                },
                at.y,
            );
            return true;
        }
        let high = (m.mouseData >> 16) as i16 as i32;
        let press = |button, down| Event::Button { button, down };
        tell_mac(match message {
            // The pointer stands still, so this is how far the mouse wanted to move it.
            WM_MOUSEMOVE => Event::Move {
                x: m.pt.x - at.x,
                y: m.pt.y - at.y,
            },
            WM_LBUTTONDOWN | WM_LBUTTONUP => press(0, message == WM_LBUTTONDOWN),
            WM_RBUTTONDOWN | WM_RBUTTONUP => press(1, message == WM_RBUTTONDOWN),
            WM_MBUTTONDOWN | WM_MBUTTONUP => press(2, message == WM_MBUTTONDOWN),
            WM_XBUTTONDOWN | WM_XBUTTONUP => {
                press(if high == 2 { 4 } else { 3 }, message == WM_XBUTTONDOWN)
            }
            WM_MOUSEWHEEL => Event::Wheel { x: 0, y: high },
            WM_MOUSEHWHEEL => Event::Wheel { x: high, y: 0 },
            _ => return true,
        });
        true
    }
}

unsafe extern "system" fn on_mouse(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if code == HC_ACTION as i32 && relay(wp as u32, &*(lp as *const MSLLHOOKSTRUCT)) {
            return 1;
        }
        CallNextHookEx(0, code, wp, lp)
    }
}

/// Its own thread, so a busy tray menu never makes the Windows mouse stutter.
fn watch_mouse() {
    thread::spawn(|| unsafe {
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
        if SetWindowsHookExW(WH_MOUSE_LL, Some(on_mouse), GetModuleHandleW(null()), 0) == 0 {
            return;
        }
        let mut msg: MSG = zeroed();
        while GetMessageW(&mut msg, 0, 0, 0) > 0 {}
    });
}

/// The events for the Mac, and how many microseconds the oldest of them waited here.
pub fn mouse_events(wait: Duration) -> (Vec<Event>, u32) {
    let queue = QUEUE.lock().unwrap();
    let (mut queue, _) = READY
        .wait_timeout_while(queue, wait, |q| {
            q.0.is_empty() && !WAKE.swap(false, Relaxed)
        })
        .unwrap();
    let waited = queue
        .1
        .take()
        .map_or(0, |since| since.elapsed().as_micros());
    (
        std::mem::take(&mut queue.0),
        waited.min(u32::MAX as u128) as u32,
    )
}

pub fn mouse_apply(events: Vec<Event>) {
    HEARD.store(unsafe { GetTickCount64() }, Relaxed);
    for event in events {
        if let Event::Leave { y } = event
            && AWAY.swap(false, Relaxed)
        {
            let [left, top, width, height] = desktop();
            let x = if MAC_ON_RIGHT.load(Relaxed) {
                left + width - 2
            } else {
                left + 1
            };
            unsafe { SetCursorPos(x, top + (y * (height - 1) as f32) as i32) };
        }
    }
}

pub fn mouse_link(up: bool) {
    unsafe {
        HEARD.store(GetTickCount64(), Relaxed);
        if up {
            // The thread that carries the mouse must not queue behind ordinary work.
            SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
        }
    }
    LINKED.store(up, Relaxed);
    AWAY.store(false, Relaxed);
    *QUEUE.lock().unwrap() = (Vec::new(), None);
}

pub fn downloads() -> PathBuf {
    // ponytail: the usual place. Ask Windows (SHGetKnownFolderPath) if Downloads was moved.
    PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join("Downloads")
}

/// Opens the folder with the new file selected, so it is obvious that it arrived.
pub fn arrived(saved: &[PathBuf]) {
    if let Some(last) = saved.last() {
        let pick = wide(&format!("/select,\"{}\"", last.display()));
        unsafe {
            ShellExecuteW(
                0,
                w!("open"),
                w!("explorer.exe"),
                pick.as_ptr(),
                null(),
                SW_SHOWNORMAL as i32,
            )
        };
    }
}

const SHOW_CATCHER: u32 = WM_APP + 1;
const HIDE_CATCHER: u32 = WM_APP + 2;
const SHOW_SHELF: u32 = WM_APP + 3;
/// What the Mac copied, newest first, and the window at the screen edge that shows it as cards.
static CARDS: Mutex<Vec<String>> = Mutex::new(Vec::new());
static SHELF: AtomicIsize = AtomicIsize::new(0);
const KEPT: usize = 5;

pub fn card(text: &str) {
    let mut cards = CARDS.lock().unwrap();
    cards.retain(|c| c != text);
    cards.insert(0, text.to_owned());
    cards.truncate(KEPT);
    drop(cards);
    // Says so in the Mac's log, without the text itself.
    let length = text.chars().count();
    let mut out = files::OUTBOX.lock().unwrap();
    out.note(format!(
        "Windows is showing a card from the Mac, {length} characters"
    ));
    drop(out);
    unsafe { PostMessageW(WINDOW.load(Ordering::Acquire), SHOW_SHELF, 0, 0) };
}

/// Windows already tells ClipBridge's own clipboard writes apart by their owner.
pub fn settled() {}

/// Something is waiting to go to the Mac, so don't sit out the pause.
pub fn nudge() {
    WAKE.store(true, Relaxed);
    READY.notify_one();
}

/// Width of the shelf, height of one card and the gap between cards, in real pixels.
fn card_sizes() -> [i32; 3] {
    let scale = unsafe { GetDpiForSystem() } as i32;
    [316, 60, 8].map(|size| size * scale / 96)
}

unsafe fn show_shelf() {
    unsafe {
        let count = CARDS.lock().unwrap().len() as i32;
        if count == 0 {
            return;
        }
        let [w, card, gap] = card_sizes();
        let [left, top, width, height] = desktop();
        let x = if MAC_ON_RIGHT.load(Relaxed) {
            left + width - w - gap
        } else {
            left + gap
        };
        let shelf = SHELF.load(Ordering::Acquire);
        SetWindowPos(
            shelf,
            HWND_TOPMOST,
            x,
            top + height / 6,
            w,
            count * (card + gap) + gap,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        InvalidateRect(shelf, null(), 1);
        SetTimer(WINDOW.load(Ordering::Acquire), 3, 7000, None);
    }
}

/// The cards never become the active window, so typing stays in the app the user is in.
unsafe extern "system" fn shelf(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        let [_, card, gap] = card_sizes();
        match msg {
            WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
            WM_LBUTTONUP => {
                let y = (lp >> 16) as i16 as i32;
                let text = CARDS
                    .lock()
                    .unwrap()
                    .get((y / (card + gap)) as usize)
                    .cloned();
                ShowWindow(hwnd, SW_HIDE);
                if let Some(text) = text {
                    super::paste_card(text);
                }
                0
            }
            WM_PAINT => {
                let cards = CARDS.lock().unwrap().clone();
                let mut paint: PAINTSTRUCT = zeroed();
                let dc = BeginPaint(hwnd, &mut paint);
                let mut area: RECT = zeroed();
                GetClientRect(hwnd, &mut area);
                FillRect(dc, &area, GetStockObject(BLACK_BRUSH));
                SetBkMode(dc, TRANSPARENT as i32);
                let face = w!("Segoe UI");
                let small = CreateFontW(-(card / 5), 0, 0, 0, 400, 0, 0, 0, 0, 0, 0, 0, 0, face);
                let big = CreateFontW(-(card * 3 / 10), 0, 0, 0, 400, 0, 0, 0, 0, 0, 0, 0, 0, face);
                let fill = CreateSolidBrush(0x0032_2E2C);
                let one_line = DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS;
                let old = SelectObject(dc, small);
                for (i, text) in cards.iter().enumerate() {
                    let top = gap + i as i32 * (card + gap);
                    let back = RECT {
                        left: gap,
                        top,
                        right: area.right - gap,
                        bottom: top + card,
                    };
                    FillRect(dc, &back, fill);
                    let mut from = RECT {
                        left: back.left + gap + gap / 2,
                        top: top + gap * 3 / 4,
                        right: back.right - gap,
                        bottom: top + card * 2 / 5,
                    };
                    SelectObject(dc, small);
                    SetTextColor(dc, 0x00A0_A0A0);
                    let label = wide("From your Mac · click to paste");
                    DrawTextW(dc, label.as_ptr(), -1, &mut from, one_line);
                    let mut body = RECT {
                        top: from.bottom,
                        bottom: back.bottom - gap / 2,
                        ..from
                    };
                    SelectObject(dc, big);
                    SetTextColor(dc, 0x00FF_FFFF);
                    let line = wide(&preview(text));
                    DrawTextW(dc, line.as_ptr(), -1, &mut body, one_line | DT_VCENTER);
                }
                SelectObject(dc, old);
                DeleteObject(small);
                DeleteObject(big);
                DeleteObject(fill);
                EndPaint(hwnd, &paint);
                0
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}
/// A window at the edge of the screen that faces the Mac. It can't be seen until a drag with files
/// is over it. Then it becomes a label, and whatever is dropped on it goes to the Mac.
static CATCHER: AtomicIsize = AtomicIsize::new(0);
static CATCHING: AtomicBool = AtomicBool::new(false);
static CATCH_Y: AtomicI32 = AtomicI32::new(0);
static HAS_FILES: AtomicBool = AtomicBool::new(false);

unsafe fn show_catcher(y: i32) {
    unsafe {
        let scale = GetDpiForSystem() as i32;
        let (w, h) = (250 * scale / 96, 56 * scale / 96);
        let [left, top, width, height] = desktop();
        let x = if MAC_ON_RIGHT.load(Relaxed) {
            left + width - w
        } else {
            left
        };
        let y = (y - h / 2).clamp(top, (top + height - h).max(top));
        SetWindowPos(
            CATCHER.load(Ordering::Acquire),
            HWND_TOPMOST,
            x,
            y,
            w,
            h,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
    }
}

/// Alpha 1 is invisible to the eye but still counts as a window under the pointer.
unsafe fn label(visible: bool) {
    unsafe {
        let alpha = if visible { 235 } else { 1 };
        SetLayeredWindowAttributes(CATCHER.load(Ordering::Acquire), 0, alpha, LWA_ALPHA);
    }
}

unsafe fn hide_catcher() {
    unsafe {
        label(false);
        ShowWindow(CATCHER.load(Ordering::Acquire), SW_HIDE);
    }
}

unsafe extern "system" fn catcher(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if msg != WM_PAINT {
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        let mut paint: PAINTSTRUCT = zeroed();
        let dc = BeginPaint(hwnd, &mut paint);
        let mut area: RECT = zeroed();
        GetClientRect(hwnd, &mut area);
        FillRect(dc, &area, GetStockObject(BLACK_BRUSH));
        SetBkMode(dc, TRANSPARENT as i32);
        SetTextColor(dc, 0x00FF_FFFF);
        let size = -(area.bottom * 2 / 7);
        let font = CreateFontW(size, 0, 0, 0, 600, 0, 0, 0, 0, 0, 0, 0, 0, w!("Segoe UI"));
        let old = SelectObject(dc, font);
        let text = wide("Drop to send to your Mac");
        let place = DT_CENTER | DT_VCENTER | DT_SINGLELINE;
        DrawTextW(dc, text.as_ptr(), -1, &mut area, place);
        SelectObject(dc, old);
        DeleteObject(font);
        EndPaint(hwnd, &paint);
        0
    }
}

/// What Windows calls while a drag is over the catcher. A COM object is a pointer to a pointer to
/// its table of functions, and Windows only ever reads this one, so it can be a plain static.
#[repr(C)]
struct DropTable {
    query: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    enter: unsafe extern "system" fn(*mut c_void, *mut c_void, u32, POINTL, *mut u32) -> HRESULT,
    over: unsafe extern "system" fn(*mut c_void, u32, POINTL, *mut u32) -> HRESULT,
    leave: unsafe extern "system" fn(*mut c_void) -> HRESULT,
    drop: unsafe extern "system" fn(*mut c_void, *mut c_void, u32, POINTL, *mut u32) -> HRESULT,
}
#[repr(C)]
struct DropTarget(*const DropTable);
unsafe impl Sync for DropTarget {}
static DROP_TABLE: DropTable = DropTable {
    query: drop_query,
    add: drop_count,
    release: drop_count,
    enter: drop_enter,
    over: drop_over,
    leave: drop_leave,
    drop: drop_drop,
};
static DROP_TARGET: DropTarget = DropTarget(&DROP_TABLE);

unsafe extern "system" fn drop_query(
    this: *mut c_void,
    id: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    unsafe {
        let id = &*id;
        // The names of IUnknown and IDropTarget differ only in their first number.
        let ours = matches!(id.data1, 0 | 0x122)
            && id.data2 == 0
            && id.data3 == 0
            && id.data4 == [0xC0, 0, 0, 0, 0, 0, 0, 0x46];
        *out = if ours { this } else { null_mut() };
        if ours { S_OK } else { E_NOINTERFACE }
    }
}

/// The object lives as long as the program, so there is nothing to count.
unsafe extern "system" fn drop_count(_: *mut c_void) -> u32 {
    1
}

fn file_list() -> FORMATETC {
    FORMATETC {
        cfFormat: FILES as u16,
        ptd: null_mut(),
        dwAspect: DVASPECT_CONTENT,
        lindex: -1,
        tymed: TYMED_HGLOBAL as u32,
    }
}

/// The dragged data is a COM object too: slot 5 of its table says whether it holds a format.
unsafe fn carries_files(data: *mut c_void) -> bool {
    unsafe {
        if data.is_null() {
            return false;
        }
        let table = *(data as *const *const [usize; 6]);
        let has: unsafe extern "system" fn(*mut c_void, *const FORMATETC) -> HRESULT =
            transmute((*table)[5]);
        has(data, &file_list()) == S_OK
    }
}

/// Slot 3 hands the data over. For files that is a list of full paths.
unsafe fn dragged_files(data: *mut c_void) -> Vec<PathBuf> {
    unsafe {
        let mut found = Vec::new();
        if !carries_files(data) {
            return found;
        }
        let table = *(data as *const *const [usize; 6]);
        let fetch: unsafe extern "system" fn(
            *mut c_void,
            *const FORMATETC,
            *mut STGMEDIUM,
        ) -> HRESULT = transmute((*table)[3]);
        let mut medium: STGMEDIUM = zeroed();
        if fetch(data, &file_list(), &mut medium) != S_OK {
            return found;
        }
        let list = medium.u.hGlobal as HDROP;
        for i in 0..DragQueryFileW(list, u32::MAX, null_mut(), 0) {
            let len = DragQueryFileW(list, i, null_mut(), 0) as usize;
            let mut name = vec![0u16; len + 1];
            DragQueryFileW(list, i, name.as_mut_ptr(), name.len() as u32);
            found.push(PathBuf::from(String::from_utf16_lossy(&name[..len])));
        }
        ReleaseStgMedium(&mut medium);
        found
    }
}

unsafe extern "system" fn drop_enter(
    _: *mut c_void,
    data: *mut c_void,
    _: u32,
    _: POINTL,
    effect: *mut u32,
) -> HRESULT {
    unsafe {
        let files = carries_files(data);
        HAS_FILES.store(files, Relaxed);
        label(files);
        *effect = if files {
            DROPEFFECT_COPY
        } else {
            DROPEFFECT_NONE
        };
        S_OK
    }
}

unsafe extern "system" fn drop_over(
    _: *mut c_void,
    _: u32,
    _: POINTL,
    effect: *mut u32,
) -> HRESULT {
    unsafe {
        *effect = if HAS_FILES.load(Relaxed) {
            DROPEFFECT_COPY
        } else {
            DROPEFFECT_NONE
        };
        S_OK
    }
}

unsafe extern "system" fn drop_leave(_: *mut c_void) -> HRESULT {
    unsafe { label(false) };
    S_OK
}

unsafe extern "system" fn drop_drop(
    _: *mut c_void,
    data: *mut c_void,
    _: u32,
    _: POINTL,
    effect: *mut u32,
) -> HRESULT {
    unsafe {
        let found = dragged_files(data);
        let send = LINKED.load(Relaxed) && !found.is_empty();
        // Always a copy: any other answer lets the source delete its files.
        *effect = if send {
            DROPEFFECT_COPY
        } else {
            DROPEFFECT_NONE
        };
        if send {
            let mut out = files::OUTBOX.lock().unwrap();
            out.note(format!("{} dropped for the Mac", found.len()));
            out.add(found);
            drop(out);
            WAKE.store(true, Relaxed);
            READY.notify_one();
        } else {
            MessageBeep(MB_ICONWARNING);
        }
        CATCHING.store(false, Relaxed);
        hide_catcher();
        S_OK
    }
}

/// Windows starts everything listed under this key when the user signs in.
const RUN_KEY: *const u16 = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");

fn starts_at_login() -> bool {
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            RUN_KEY,
            w!("ClipBridge"),
            RRF_RT_REG_SZ,
            null_mut(),
            null_mut(),
            null_mut(),
        ) == ERROR_SUCCESS
    }
}

fn set_login(on: bool) {
    unsafe {
        if !on {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, w!("ClipBridge"));
        } else if let Ok(exe) = std::env::current_exe() {
            // Quoted, because the path may hold spaces.
            let command = wide(&format!("\"{}\"", exe.display()));
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                RUN_KEY,
                w!("ClipBridge"),
                REG_SZ,
                command.as_ptr().cast(),
                (command.len() * 2) as u32,
            );
        }
    }
}

/// The file only exists when the Mac stands on the left.
fn side_file() -> PathBuf {
    directory().join("mac-on-left")
}

unsafe extern "system" fn window(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_HOTKEY if wp == 1 || wp == 2 => {
                super::shortcut(if wp == 1 { Action::Copy } else { Action::Paste });
                0
            }
            SHOW_CATCHER => {
                show_catcher(lp as i32);
                0
            }
            // The drop itself arrives after the button comes up, so wait before hiding.
            HIDE_CATCHER => {
                SetTimer(hwnd, 2, 500, None);
                0
            }
            WM_TIMER if wp == 2 => {
                KillTimer(hwnd, 2);
                if !CATCHING.load(Relaxed) {
                    hide_catcher();
                }
                0
            }
            SHOW_SHELF => {
                show_shelf();
                0
            }
            WM_TIMER if wp == 3 => {
                KillTimer(hwnd, 3);
                ShowWindow(SHELF.load(Ordering::Acquire), SW_HIDE);
                0
            }
            // Many apps are still finishing their copy when Windows announces it, and opening the
            // clipboard at that moment makes the copy fail for them. So look a moment later.
            WM_CLIPBOARDUPDATE => {
                SetTimer(hwnd, 4, 250, None);
                0
            }
            WM_TIMER if wp == 4 => {
                KillTimer(hwnd, 4);
                // ClipBridge's own writes are not copies. Nor is whatever a shortcut is busy with.
                if GetClipboardOwner() != hwnd
                    && BUSY.try_lock().is_ok()
                    && let Ok(text) = board(false).and_then(|board| board.read())
                {
                    super::copied(text);
                }
                0
            }
            WM_APP if matches!(lp as u32, WM_RBUTTONUP | WM_LBUTTONUP) => {
                let menu = CreatePopupMenu();
                let mut point: POINT = zeroed();
                GetCursorPos(&mut point);
                let label = wide(&format!("ClipBridge · {}", *STATUS.lock().unwrap()));
                AppendMenuW(menu, MF_GRAYED, 0, label.as_ptr());
                let [copy, paste] = windows_shortcuts(WINDOWS_SHIFT.load(Relaxed));
                AppendMenuW(
                    menu,
                    MF_GRAYED,
                    0,
                    wide(&format!("Copy to bridge\t{copy}")).as_ptr(),
                );
                AppendMenuW(
                    menu,
                    MF_GRAYED,
                    0,
                    wide(&format!("Paste from bridge\t{paste}")).as_ptr(),
                );
                AppendMenuW(menu, MF_SEPARATOR, 0, null());
                let right = MAC_ON_RIGHT.load(Relaxed);
                for (id, name, on) in [
                    (2, w!("Mac is on the left"), !right),
                    (3, w!("Mac is on the right"), right),
                ] {
                    let mark = if on { MF_CHECKED } else { MF_UNCHECKED };
                    AppendMenuW(menu, MF_STRING | mark, id, name);
                }
                AppendMenuW(menu, MF_SEPARATOR, 0, null());
                AppendMenuW(menu, MF_STRING, 4, w!("Show copied items"));
                let sharing = if SHARING.load(Relaxed) {
                    MF_CHECKED
                } else {
                    MF_UNCHECKED
                };
                AppendMenuW(menu, MF_STRING | sharing, 5, w!("Share what I copy"));
                let login = if starts_at_login() {
                    MF_CHECKED
                } else {
                    MF_UNCHECKED
                };
                AppendMenuW(menu, MF_STRING | login, 6, w!("Start at login"));
                AppendMenuW(menu, MF_SEPARATOR, 0, null());
                AppendMenuW(menu, MF_STRING, 1, w!("Quit ClipBridge"));
                SetForegroundWindow(hwnd);
                let choice = TrackPopupMenu(
                    menu,
                    TPM_RETURNCMD | TPM_NONOTIFY,
                    point.x,
                    point.y,
                    0,
                    hwnd,
                    null(),
                );
                DestroyMenu(menu);
                match choice {
                    1 => {
                        DestroyWindow(hwnd);
                    }
                    4 => show_shelf(),
                    5 => {
                        SHARING.fetch_xor(true, Relaxed);
                    }
                    6 => set_login(!starts_at_login()),
                    2 | 3 => {
                        MAC_ON_RIGHT.store(choice == 3, Relaxed);
                        // If this fails, the choice still holds until ClipBridge is closed.
                        let _ = if choice == 2 {
                            fs::write(side_file(), "")
                        } else {
                            fs::remove_file(side_file())
                        };
                    }
                    _ => {}
                }
                0
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                0
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

fn register_pair(hwnd: HWND, modifiers: u32) -> Result<(), WIN32_ERROR> {
    unsafe {
        if RegisterHotKey(hwnd, 1, modifiers, VK_C as u32) == 0 {
            return Err(GetLastError());
        }
        if RegisterHotKey(hwnd, 2, modifiers, VK_V as u32) == 0 {
            let error = GetLastError();
            UnregisterHotKey(hwnd, 1);
            return Err(error);
        }
        Ok(())
    }
}

pub fn tray() -> Result<()> {
    unsafe {
        let mutex = CreateMutexW(null(), 0, w!("Local\\ClipBridge.Mac"));
        if mutex == 0 || GetLastError() == ERROR_ALREADY_EXISTS {
            return Ok(());
        }
        // Mouse positions are real pixels. Without this they disagree on a scaled display.
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        MAC_ON_RIGHT.store(!side_file().exists(), Relaxed);
        let module = GetModuleHandleW(null());
        let class = WNDCLASSW {
            lpfnWndProc: Some(window),
            hInstance: module,
            lpszClassName: w!("ClipBridge"),
            ..zeroed()
        };
        ensure!(RegisterClassW(&class) != 0, "cannot create tray class");
        let hwnd = CreateWindowExW(
            0,
            class.lpszClassName,
            w!("ClipBridge"),
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            module,
            null(),
        );
        ensure!(hwnd != 0, "cannot create tray owner");
        WINDOW.store(hwnd, Ordering::Release);
        // Windows offers file drags through OLE, on the thread that owns the window.
        OleInitialize(null());
        let drop_class = WNDCLASSW {
            lpfnWndProc: Some(catcher),
            hInstance: module,
            lpszClassName: w!("ClipBridgeDrop"),
            ..zeroed()
        };
        RegisterClassW(&drop_class);
        let zone = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
            drop_class.lpszClassName,
            null(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            0,
            0,
            module,
            null(),
        );
        CATCHER.store(zone, Ordering::Release);
        label(false);
        let ready = RegisterDragDrop(zone, &DROP_TARGET as *const DropTarget as *mut c_void);
        let shelf_class = WNDCLASSW {
            lpfnWndProc: Some(shelf),
            hInstance: module,
            lpszClassName: w!("ClipBridgeShelf"),
            hCursor: LoadCursorW(0, IDC_HAND),
            ..zeroed()
        };
        RegisterClassW(&shelf_class);
        let cards = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
            shelf_class.lpszClassName,
            null(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            0,
            0,
            module,
            null(),
        );
        SetLayeredWindowAttributes(cards, 0, 242, LWA_ALPHA);
        SHELF.store(cards, Ordering::Release);
        // From now on Windows says so whenever anything is copied.
        AddClipboardFormatListener(hwnd);
        files::OUTBOX.lock().unwrap().note(format!(
            "Windows drop label: window {}, result {ready:#x}",
            zone != 0
        ));
        let modifiers = MOD_NOREPEAT | MOD_CONTROL | MOD_ALT;
        let mut registered = register_pair(hwnd, modifiers);
        if registered == Err(ERROR_HOTKEY_ALREADY_REGISTERED) {
            registered = register_pair(hwnd, modifiers | MOD_SHIFT);
            WINDOWS_SHIFT.store(registered.is_ok(), Relaxed);
        }
        if let Err(error) = registered {
            let message = wide(&format!(
                "ClipBridge couldn't register shortcuts (Windows error {error}). Free Ctrl+Alt+C and Ctrl+Alt+V or the same pair with Shift, then restart ClipBridge."
            ));
            MessageBoxW(hwnd, message.as_ptr(), w!("ClipBridge"), MB_ICONWARNING);
            return Ok(());
        }
        watch_mouse();
        start_sync();
        let mut icon = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_ICON | NIF_TIP | NIF_MESSAGE,
            uCallbackMessage: WM_APP,
            hIcon: LoadIconW(module, 1 as _),
            ..zeroed()
        };
        if icon.hIcon == 0 {
            icon.hIcon = LoadIconW(0, IDI_APPLICATION);
        }
        let mut last = "";
        let mut msg: MSG = zeroed();
        let restart = RegisterWindowMessageW(w!("TaskbarCreated"));
        SetTimer(hwnd, 1, 700, None);
        loop {
            let text = *STATUS.lock().unwrap();
            if last != text {
                let tip = wide(&format!("ClipBridge · {text}"));
                icon.szTip[..tip.len()].copy_from_slice(&tip);
                let action = if last.is_empty() { NIM_ADD } else { NIM_MODIFY };
                last = if Shell_NotifyIconW(action, &icon) != 0 {
                    text
                } else {
                    ""
                };
            }
            if GetMessageW(&mut msg, 0, 0, 0) <= 0 {
                break;
            }
            if msg.message == restart {
                last = "";
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        Shell_NotifyIconW(NIM_DELETE, &icon);
        Ok(())
    }
}
