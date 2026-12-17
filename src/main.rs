#![cfg_attr(windows, windows_subsystem = "windows")]

use anyhow::{Result, ensure};
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use std::{
    fs,
    io::{Read, Write},
    net::{SocketAddr, SocketAddrV6, TcpStream, UdpSocket},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    thread,
    time::Duration,
};

mod files;
mod mouse;
#[cfg_attr(target_os = "macos", path = "mac.rs")]
#[cfg_attr(windows, path = "windows.rs")]
mod platform;
use files::Piece;
use mouse::Event;

const PORT: u16 = 52468;
const LIMIT: usize = 1024 * 1024;
const WAITING: &str = "Waiting for the other computer";
const CONNECTED: &str = "Connected over Thunderbolt";
static STATUS: Mutex<&'static str> = Mutex::new(WAITING);
static WINDOWS_SHIFT: AtomicBool = AtomicBool::new(false);

fn windows_shortcuts(shift: bool) -> [&'static str; 2] {
    if shift {
        ["Ctrl+Alt+Shift+C", "Ctrl+Alt+Shift+V"]
    } else {
        ["Ctrl+Alt+C", "Ctrl+Alt+V"]
    }
}

fn status(s: &'static str) {
    *STATUS.lock().unwrap() = s;
}

fn directory() -> PathBuf {
    #[cfg(windows)]
    return PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap()).join("ClipBridge");
    #[cfg(target_os = "macos")]
    return PathBuf::from(std::env::var_os("HOME").unwrap())
        .join("Library/Application Support/ClipBridge");
}

const HELLO: &[u8] = b"ClipBridge/5";

fn discover(socket: &UdpSocket, index: u32) -> Result<SocketAddrV6> {
    let mut buf = [0; 32];
    loop {
        let (len, source) = socket.recv_from(&mut buf)?;
        if let SocketAddr::V6(addr) = source
            && index != 0
            && addr.scope_id() == index
            && addr.ip().is_unicast_link_local()
            && &buf[..len] == HELLO
        {
            return Ok(addr);
        }
    }
}

fn secure(mut tcp: TcpStream, test: bool) -> Result<impl Read + Write> {
    let dir = directory();
    let mut trust = rustls::RootCertStore::empty();
    trust.add(CertificateDer::from(fs::read(dir.join("peer.der"))?))?;
    let cert = vec![CertificateDer::from(fs::read(dir.join("public.der"))?)];
    let key =
        PrivateKeyDer::try_from(fs::read(dir.join("private.der"))?).map_err(anyhow::Error::msg)?;
    let protocol = if test {
        "clipbridge-check/5"
    } else {
        "clipbridge/5"
    };
    tcp.set_nodelay(true)?;
    tcp.set_read_timeout(Some(Duration::from_secs(5)))?;
    tcp.set_write_timeout(Some(Duration::from_secs(5)))?;
    #[cfg(target_os = "macos")]
    let mut session = {
        let verifier = rustls::server::WebPkiClientVerifier::builder(trust.into()).build()?;
        let mut config = rustls::ServerConfig::builder()
            .with_client_cert_verifier(verifier)
            .with_single_cert(cert, key)?;
        config.alpn_protocols = vec![protocol.as_bytes().to_vec()];
        rustls::ServerConnection::new(config.into())?
    };
    #[cfg(windows)]
    let mut session = {
        let mut config = rustls::ClientConfig::builder()
            .with_root_certificates(trust)
            .with_client_auth_cert(cert, key)?;
        config.alpn_protocols = vec![protocol.as_bytes().to_vec()];
        rustls::ClientConnection::new(config.into(), "mac.clipbridge.local".try_into()?)?
    };
    session.complete_io(&mut tcp)?;
    ensure!(
        session.alpn_protocol() == Some(protocol.as_bytes()),
        "wrong peer protocol"
    );
    Ok(rustls::StreamOwned::new(session, tcp))
}

/// One message. Each side sends one, then waits for the other's.
#[derive(Debug, Default, PartialEq)]
struct Frame {
    text: String,
    events: Vec<Event>,
    piece: Option<Piece>,
    /// How long the oldest mouse event waited before this was sent, in microseconds.
    waited: u32,
}

impl Frame {
    fn write(&self, w: &mut impl Write) -> Result<()> {
        let text = self.text.as_bytes();
        ensure!(text.len() <= LIMIT && !text.contains(&0), "invalid text");
        ensure!(self.events.len() <= mouse::MOST, "too many mouse events");
        let piece = self.piece.as_ref().map(Piece::encode).unwrap_or_default();
        ensure!(piece.len() <= files::CHUNK + 1, "piece too large");
        let mut out = Vec::with_capacity(14 + text.len() + piece.len());
        out.extend((text.len() as u32).to_be_bytes());
        out.extend((self.events.len() as u16).to_be_bytes());
        out.extend((piece.len() as u32).to_be_bytes());
        out.extend(self.waited.to_be_bytes());
        out.extend(text);
        out.extend(self.events.iter().flat_map(|e| e.encode()));
        out.extend(piece);
        w.write_all(&out)?;
        w.flush()?;
        Ok(())
    }

    fn read(r: &mut impl Read) -> Result<Self> {
        let mut header = [0; 14];
        r.read_exact(&mut header)?;
        let len = u32::from_be_bytes(header[..4].try_into()?) as usize;
        let count = u16::from_be_bytes(header[4..6].try_into()?) as usize;
        let piece = u32::from_be_bytes(header[6..10].try_into()?) as usize;
        ensure!(len <= LIMIT, "clipboard too large");
        ensure!(count <= mouse::MOST, "too many mouse events");
        ensure!(piece <= files::CHUNK + 1, "piece too large");
        let mut text = vec![0; len];
        r.read_exact(&mut text)?;
        ensure!(!text.contains(&0), "embedded NUL");
        let mut raw = vec![0; count * mouse::SIZE];
        r.read_exact(&mut raw)?;
        let events = raw
            .chunks(mouse::SIZE)
            .map(Event::decode)
            .collect::<Result<_>>()?;
        let mut raw = vec![0; piece];
        r.read_exact(&mut raw)?;
        Ok(Frame {
            text: String::from_utf8(text)?,
            events,
            piece: if raw.is_empty() {
                None
            } else {
                Some(Piece::decode(&raw)?)
            },
            waited: u32::from_be_bytes(header[10..].try_into()?),
        })
    }
}

/// With CLIPBRIDGE_STATS set, says every few seconds how long mouse events waited on Windows.
#[cfg(target_os = "macos")]
fn stats(waited: u32) {
    static SEEN: Mutex<(Vec<u32>, Option<std::time::Instant>)> = Mutex::new((Vec::new(), None));
    if std::env::var_os("CLIPBRIDGE_STATS").is_none() {
        return;
    }
    let mut seen = SEEN.lock().unwrap();
    seen.0.push(waited);
    let since = *seen.1.get_or_insert_with(std::time::Instant::now);
    if since.elapsed() > Duration::from_secs(5) {
        seen.0.sort();
        let at = |part: f64| seen.0[((seen.0.len() - 1) as f64 * part) as usize] as f64 / 1000.;
        eprintln!(
            "ClipBridge: {} mouse updates in {:.1} s. Waited on Windows: middle {:.2} ms, 95% under {:.2} ms, longest {:.2} ms",
            seen.0.len(),
            since.elapsed().as_secs_f64(),
            at(0.5),
            at(0.95),
            at(1.)
        );
        *seen = (Vec::new(), None);
    }
}

trait Clipboard {
    type Backup;
    fn version(&self) -> u64;
    fn read(&self) -> Result<String>;
    fn write(&self, expected: u64, text: &str) -> Result<u64>;
    fn save(&self) -> Result<Self::Backup>;
    fn restore(&self, expected: u64, backup: Self::Backup) -> Result<()>;
}

#[derive(Default)]
struct Bridge {
    text: String,
    pending: bool,
}

type Session = Arc<Mutex<Bridge>>;
static SESSION: Mutex<Option<Session>> = Mutex::new(None);
static BUSY: Mutex<()> = Mutex::new(());

impl Bridge {
    fn outgoing(&mut self) -> String {
        if std::mem::take(&mut self.pending) {
            self.text.clone()
        } else {
            String::new()
        }
    }

    /// True when the other computer sent something new.
    fn incoming(&mut self, text: String) -> bool {
        let fresh = !self.pending && !text.is_empty();
        if fresh {
            self.text = text;
        }
        fresh
    }
}

/// Off while the user has paused sharing from the menu.
static SHARING: AtomicBool = AtomicBool::new(true);

/// The local clipboard has new text. Offer it to the other computer, where it shows up as a card.
/// Nothing is put on the other computer's clipboard until its user clicks that card.
fn copied(text: String) {
    if std::env::var_os("CLIPBRIDGE_STATS").is_some() {
        let length = text.chars().count();
        eprintln!("ClipBridge: noticed a copy here, {length} characters");
    }
    if !SHARING.load(Relaxed) || text.trim().is_empty() || text.len() > LIMIT || text.contains('\0')
    {
        return;
    }
    let Some(session) = SESSION.lock().unwrap().clone() else {
        return;
    };
    let mut bridge = session.lock().unwrap();
    // Also skips what just arrived from the other side and was pasted here.
    if bridge.text != text {
        *bridge = Bridge {
            text,
            pending: true,
        };
        drop(bridge);
        platform::nudge();
    }
}

/// One line for a card, however long or oddly spaced the copied text is.
fn preview(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() > 120 {
        line.chars().take(119).collect::<String>() + "…"
    } else {
        line
    }
}

/// Pastes a card into the app in front, the way the paste shortcut does, and puts the user's own
/// clipboard back afterwards. Works without a link, so cards stay useful after the cable is out.
fn paste_card(text: String) {
    let target = platform::focus();
    thread::spawn(move || {
        let Ok(_busy) = BUSY.try_lock() else { return };
        let holder: Session = Arc::new(Mutex::new(Bridge {
            text,
            pending: false,
        }));
        if let Err(err) = platform::shortcut(&holder, Action::Paste, target) {
            eprintln!("ClipBridge: the card was not pasted: {err}");
            platform::beep();
        }
        platform::settled();
    });
}

#[derive(Clone, Copy, PartialEq)]
enum Action {
    Copy,
    Paste,
}

fn copy_selection(board: &impl Clipboard, press: impl FnOnce() -> Result<()>) -> Result<String> {
    let before = board.version();
    let backup = board.save()?;
    ensure!(
        before == board.version(),
        "clipboard changed while saving for Copy"
    );
    press()?;
    for _ in 0..80 {
        thread::sleep(Duration::from_millis(10));
        let copied = board.version();
        if copied == before {
            continue;
        }
        let text = board.read();
        ensure!(board.version() == copied, "clipboard changed during copy");
        board.restore(copied, backup)?;
        let text = text?;
        ensure!(
            !text.is_empty() && text.len() <= LIMIT && !text.contains('\0'),
            "not shareable text"
        );
        return Ok(text);
    }
    anyhow::bail!("no selection copied")
}

fn paste_selection(
    board: &impl Clipboard,
    text: &str,
    press: impl FnOnce() -> Result<()>,
) -> Result<()> {
    ensure!(!text.is_empty(), "bridge is empty");
    let before = board.version();
    let backup = board.save()?;
    let written = board.write(before, text)?;
    ensure!(
        written != before && written == board.version(),
        "clipboard changed before Paste"
    );
    let result = press();
    // Apps handle Paste asynchronously. Never restore over a newer user copy.
    if result.is_ok() {
        thread::sleep(Duration::from_millis(350));
    }
    board.restore(written, backup)?;
    result
}

fn perform(
    bridge: &Session,
    board: &impl Clipboard,
    action: Action,
    press: impl FnOnce() -> Result<()>,
) -> Result<()> {
    match action {
        Action::Copy => {
            let text = copy_selection(board, press)?;
            *bridge.lock().unwrap() = Bridge {
                text,
                pending: true,
            };
            Ok(())
        }
        Action::Paste => {
            let text = bridge.lock().unwrap().text.clone();
            paste_selection(board, &text, press)
        }
    }
}

fn wait_release(held: impl Fn() -> bool) -> Result<()> {
    for _ in 0..150 {
        if !held() {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(10));
    }
    anyhow::bail!("release the shortcut keys")
}

fn shortcut(action: Action) {
    let Some(session) = SESSION.lock().unwrap().clone() else {
        platform::beep();
        return;
    };
    let target = platform::focus();
    thread::spawn(move || {
        let Ok(_busy) = BUSY.try_lock() else { return };
        let result = platform::shortcut(&session, action, target);
        platform::settled();
        if SESSION
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|s| Arc::ptr_eq(s, &session))
        {
            if result.is_ok() {
                status(CONNECTED);
            } else {
                status(if action == Action::Copy {
                    "Select plain text, then try copying again."
                } else {
                    "Copy text with the bridge shortcut first."
                });
                platform::beep();
            }
        }
    });
}

/// The Mac asks, Windows answers. While `live`, Windows holds its answer until the mouse does
/// something, a file is on its way, or a tenth of a second has passed. So the mouse never waits for
/// a timer, and an idle link stays quiet.
fn round(
    io: &mut (impl Read + Write),
    bridge: &Session,
    inbox: &mut files::Inbox,
    live: bool,
) -> Result<()> {
    #[cfg(target_os = "macos")]
    Frame {
        text: bridge.lock().unwrap().outgoing(),
        events: platform::mouse_events(),
        piece: files::OUTBOX.lock().unwrap().next(),
        waited: 0,
    }
    .write(io)?;
    let frame = Frame::read(io)?;
    if bridge.lock().unwrap().incoming(frame.text.clone()) && live {
        platform::card(&frame.text);
    }
    #[cfg(target_os = "macos")]
    if !frame.events.is_empty() {
        stats(frame.waited);
    }
    platform::mouse_apply(frame.events);
    let busy = frame.piece.is_some();
    match frame.piece {
        Some(Piece::Note(text)) => eprintln!("ClipBridge: other computer: {text}"),
        Some(piece) => match inbox.take(piece) {
            Ok(Some(saved)) => platform::arrived(&saved),
            Ok(None) => {}
            Err(err) => {
                eprintln!("ClipBridge: {err}");
                let mut out = files::OUTBOX.lock().unwrap();
                out.note(format!("could not save a file: {err}"));
            }
        },
        None => {}
    }
    #[cfg(target_os = "macos")]
    let _ = (busy, live);
    #[cfg(windows)]
    {
        let busy = busy || inbox.busy() || files::OUTBOX.lock().unwrap().busy();
        let wait = Duration::from_millis(if live && !busy { 100 } else { 0 });
        let (events, waited) = platform::mouse_events(wait);
        Frame {
            text: bridge.lock().unwrap().outgoing(),
            events,
            piece: files::OUTBOX.lock().unwrap().next(),
            waited,
        }
        .write(io)?;
    }
    Ok(())
}

fn run(test: bool) -> Result<()> {
    let tcp = platform::connect()?;
    let mut io = secure(tcp, test)?;
    // Tell the Mac which pair Windows actually registered.
    #[cfg(windows)]
    {
        io.write_all(&[u8::from(WINDOWS_SHIFT.load(Relaxed))])?;
        io.flush()?;
    }
    #[cfg(target_os = "macos")]
    {
        let mut shift = [0];
        io.read_exact(&mut shift)?;
        ensure!(shift[0] <= 1, "invalid Windows shortcut flag");
        WINDOWS_SHIFT.store(shift[0] == 1, Relaxed);
    }
    let bridge = Session::default();
    let mut inbox = files::Inbox::new(platform::downloads());
    round(&mut io, &bridge, &mut inbox, false)?;
    if test {
        let local = platform::board(true)?;
        local.write(local.version(), "local only")?;
        for (from_mac, text) in [
            (true, "Mac → Windows\nनमस्ते 🦀"),
            (false, "Windows → Mac\n café ✓"),
        ] {
            if from_mac == cfg!(target_os = "macos") {
                perform(&bridge, &local, Action::Copy, || {
                    local.write(local.version(), text)?;
                    Ok(())
                })?;
            }
            round(&mut io, &bridge, &mut inbox, false)?;
            ensure!(
                local.read()? == "local only",
                "normal clipboard overwritten"
            );
            if from_mac != cfg!(target_os = "macos") {
                perform(&bridge, &local, Action::Paste, || {
                    ensure!(local.read()? == text, "incorrect bridge paste");
                    Ok(())
                })?;
            }
            ensure!(local.read()? == "local only", "clipboard was not restored");
        }
        let started = std::time::Instant::now();
        for _ in 0..500 {
            round(&mut io, &bridge, &mut inbox, false)?;
        }
        println!("500 round trips took {:?}", started.elapsed());
        return Ok(());
    }
    *SESSION.lock().unwrap() = Some(bridge.clone());
    status(CONNECTED);
    platform::mouse_link(true);
    let ended = loop {
        if let Err(err) = round(&mut io, &bridge, &mut inbox, true) {
            break err;
        }
    };
    // Whatever was still waiting to go belonged to the link that just ended.
    files::OUTBOX.lock().unwrap().clear();
    Err(ended)
}

fn main() -> Result<()> {
    if std::env::args().nth(1).as_deref() == Some("--check") {
        let result = run(true);
        #[cfg(windows)]
        fs::write(directory().join("check.txt"), format!("{result:?}"))?;
        result?;
        println!("Both clipboard directions passed");
        return Ok(());
    }
    platform::tray()
}

fn start_sync() {
    thread::spawn(|| {
        loop {
            if let Err(err) = run(false) {
                eprintln!("ClipBridge: {err}");
            }
            platform::mouse_link(false);
            *SESSION.lock().unwrap() = None;
            status(WAITING);
            thread::sleep(Duration::from_secs(1));
        }
    });
}

#[cfg(test)]
mod tests;
