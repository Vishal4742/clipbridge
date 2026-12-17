//! Files dropped on the edge of one screen land in the Downloads folder of the other computer.
//! They travel in pieces inside the same messages as the mouse, so a big file never blocks it.

use anyhow::{Result, ensure};
use std::{
    collections::VecDeque,
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Mutex,
};

pub const CHUNK: usize = 256 * 1024;
const LONGEST_NAME: usize = 120;

#[derive(Debug, PartialEq)]
pub enum Piece {
    Start {
        name: String,
        size: u64,
    },
    Data(Vec<u8>),
    /// Everything from one drop has been sent.
    Done,
    /// A line for the other computer's log.
    Note(String),
}

impl Piece {
    pub fn encode(&self) -> Vec<u8> {
        match self {
            Piece::Start { name, size } => {
                [&[1][..], &size.to_be_bytes(), name.as_bytes()].concat()
            }
            Piece::Data(data) => [&[2][..], data].concat(),
            Piece::Done => vec![3],
            Piece::Note(text) => [&[4][..], text.as_bytes()].concat(),
        }
    }

    pub fn decode(raw: &[u8]) -> Result<Self> {
        ensure!(raw.len() <= CHUNK + 1, "piece too large");
        let text = |bytes: &[u8]| -> Result<String> {
            ensure!(bytes.len() <= 2048, "text too long");
            Ok(String::from_utf8(bytes.to_vec())?)
        };
        Ok(match raw.split_first() {
            Some((1, rest)) if rest.len() >= 8 => Piece::Start {
                size: u64::from_be_bytes(rest[..8].try_into()?),
                name: text(&rest[8..])?,
            },
            Some((2, rest)) if !rest.is_empty() => Piece::Data(rest.to_vec()),
            Some((3, [])) => Piece::Done,
            Some((4, rest)) => Piece::Note(text(rest)?),
            _ => anyhow::bail!("unknown piece"),
        })
    }
}

/// A name from the other computer is only ever used as one plain file name in Downloads.
pub fn safe_name(name: &str) -> String {
    let last = name.rsplit(['/', '\\']).next().unwrap_or("");
    let mut clean: String = last
        .chars()
        .map(|c| {
            if c.is_control() || "<>:\"/\\|?*".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    clean = clean
        .trim()
        .trim_end_matches('.')
        .trim_start_matches('.')
        .to_owned();
    if clean.chars().count() > LONGEST_NAME {
        let (stem, ext) = split(&clean);
        let ext: String = ext.chars().take(16).collect();
        let keep = LONGEST_NAME - ext.chars().count();
        clean = stem.chars().take(keep).collect::<String>() + &ext;
    }
    let stem = split(&clean).0.to_ascii_uppercase();
    // Windows treats these names as devices, whatever the extension.
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.ends_with(|c: char| c.is_ascii_digit()));
    if clean.is_empty() {
        "file".to_owned()
    } else if device {
        format!("_{clean}")
    } else {
        clean
    }
}

/// "photo.final.png" becomes ("photo.final", ".png").
fn split(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(dot) if dot > 0 => name.split_at(dot),
        _ => (name, ""),
    }
}

/// Never replaces a file that is already there: "a.png", then "a (2).png".
fn free_path(folder: &Path, name: &str) -> PathBuf {
    let (stem, ext) = split(name);
    (1..)
        .map(|n| match n {
            1 => folder.join(name),
            n => folder.join(format!("{stem} ({n}){ext}")),
        })
        .find(|path| !path.exists())
        .unwrap()
}

#[derive(Default)]
pub struct Outbox {
    waiting: VecDeque<PathBuf>,
    open: Option<(File, u64)>,
    notes: VecDeque<String>,
    started: bool,
}

pub static OUTBOX: Mutex<Outbox> = Mutex::new(Outbox {
    waiting: VecDeque::new(),
    open: None,
    notes: VecDeque::new(),
    started: false,
});

impl Outbox {
    pub fn add(&mut self, paths: impl IntoIterator<Item = PathBuf>) {
        self.waiting.extend(paths);
    }

    pub fn note(&mut self, text: impl Into<String>) {
        if self.notes.len() < 100 {
            self.notes
                .push_back(text.into().chars().take(500).collect());
        }
    }

    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub fn busy(&self) -> bool {
        self.open.is_some() || self.started || !self.waiting.is_empty() || !self.notes.is_empty()
    }

    pub fn clear(&mut self) {
        *self = Outbox::default();
    }

    pub fn next(&mut self) -> Option<Piece> {
        if let Some(note) = self.notes.pop_front() {
            return Some(Piece::Note(note));
        }
        if let Some((file, left)) = self.open.as_mut() {
            let mut data = vec![0; CHUNK.min(*left as usize)];
            if file.read_exact(&mut data).is_ok() {
                *left -= data.len() as u64;
                if *left == 0 {
                    self.open = None;
                }
                return Some(Piece::Data(data));
            }
            // The file changed under us. The next Start or Done makes the other side drop its part.
            self.open = None;
        }
        while let Some(path) = self.waiting.pop_front() {
            let Ok(file) = File::open(&path) else {
                continue;
            };
            // Folders are skipped: this sends plain files only.
            let Some(size) = file
                .metadata()
                .ok()
                .filter(|m| m.is_file())
                .map(|m| m.len())
            else {
                continue;
            };
            let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else {
                continue;
            };
            if size > 0 {
                self.open = Some((file, size));
            }
            self.started = true;
            return Some(Piece::Start { name, size });
        }
        std::mem::take(&mut self.started).then_some(Piece::Done)
    }
}

struct Incoming {
    file: File,
    part: PathBuf,
    name: String,
    left: u64,
}

pub struct Inbox {
    folder: PathBuf,
    open: Option<Incoming>,
    arrived: Vec<PathBuf>,
}

impl Inbox {
    pub fn new(folder: PathBuf) -> Self {
        Inbox {
            folder,
            open: None,
            arrived: Vec::new(),
        }
    }

    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub fn busy(&self) -> bool {
        self.open.is_some()
    }

    /// Returns the saved files once a whole drop has arrived.
    pub fn take(&mut self, piece: Piece) -> Result<Option<Vec<PathBuf>>> {
        match piece {
            Piece::Start { name, size } => {
                self.abort();
                fs::create_dir_all(&self.folder)?;
                let name = safe_name(&name);
                let part = free_path(&self.folder, &format!("{name}.part"));
                let file = File::create_new(&part)?;
                self.open = Some(Incoming {
                    file,
                    part,
                    name,
                    left: size,
                });
                if size == 0 {
                    self.finish()?;
                }
            }
            Piece::Data(data) => {
                // Data without a file belongs to one we already gave up on.
                let Some(open) = self.open.as_mut() else {
                    return Ok(None);
                };
                let fits = data.len() as u64 <= open.left;
                if !fits || open.file.write_all(&data).is_err() {
                    self.abort();
                    anyhow::bail!(if fits {
                        "could not write the file"
                    } else {
                        "more data than announced"
                    });
                }
                open.left -= data.len() as u64;
                if open.left == 0 {
                    self.finish()?;
                }
            }
            Piece::Done => {
                self.abort();
                if !self.arrived.is_empty() {
                    return Ok(Some(std::mem::take(&mut self.arrived)));
                }
            }
            Piece::Note(_) => {}
        }
        Ok(None)
    }

    fn finish(&mut self) -> Result<()> {
        let Some(open) = self.open.take() else {
            return Ok(());
        };
        drop(open.file);
        let path = free_path(&self.folder, &open.name);
        if let Err(err) = fs::rename(&open.part, &path) {
            let _ = fs::remove_file(&open.part);
            return Err(err.into());
        }
        self.arrived.push(path);
        Ok(())
    }

    /// A half-received file is never left behind.
    pub fn abort(&mut self) {
        if let Some(open) = self.open.take() {
            drop(open.file);
            let _ = fs::remove_file(&open.part);
        }
    }
}

impl Drop for Inbox {
    fn drop(&mut self) {
        self.abort();
    }
}

#[cfg(test)]
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("clipbridge-test-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn pieces_survive_the_trip_and_bad_ones_are_refused() {
    for piece in [
        Piece::Start {
            name: "फ़ोटो 1.png".into(),
            size: u64::MAX,
        },
        Piece::Data(vec![0, 255, 7]),
        Piece::Data(vec![9; CHUNK]),
        Piece::Done,
        Piece::Note("hello".into()),
    ] {
        assert_eq!(Piece::decode(&piece.encode()).unwrap(), piece);
    }
    for bad in [
        &[][..],
        &[0],
        &[1, 0, 0],
        &[2],
        &[3, 0],
        &[9, 1],
        &[4, 0xff],
    ] {
        assert!(Piece::decode(bad).is_err(), "{bad:?}");
    }
    assert!(Piece::decode(&vec![2; CHUNK + 2]).is_err());
}

#[test]
fn names_from_the_other_computer_cannot_leave_the_folder() {
    for (given, safe) in [
        ("photo.png", "photo.png"),
        ("../../etc/passwd", "passwd"),
        ("C:\\Windows\\System32\\cmd.exe", "cmd.exe"),
        ("..", "file"),
        ("", "file"),
        ("/", "file"),
        (".bashrc", "bashrc"),
        ("a<b>c:d|e?f*.txt", "a_b_c_d_e_f_.txt"),
        ("line\nbreak.txt", "line_break.txt"),
        ("trailing.dot. ", "trailing.dot"),
        ("CON", "_CON"),
        ("nul.txt", "_nul.txt"),
        ("com1.log", "_com1.log"),
        ("command.txt", "command.txt"),
    ] {
        assert_eq!(safe_name(given), safe, "{given:?}");
    }
    let long = safe_name(&format!("{}.jpeg", "ñ".repeat(400)));
    assert_eq!(long.chars().count(), LONGEST_NAME);
    assert!(long.ends_with(".jpeg"));
}

#[test]
fn a_drop_arrives_whole_and_never_replaces_a_file() -> Result<()> {
    let (from, to) = (scratch("from"), scratch("to"));
    let big: Vec<u8> = (0..CHUNK * 2 + 77).map(|i| (i % 251) as u8).collect();
    fs::write(from.join("big.bin"), &big)?;
    fs::write(from.join("empty.txt"), "")?;
    fs::create_dir(from.join("folder"))?;
    fs::write(to.join("big.bin"), "already here")?;

    let mut out = Outbox::default();
    out.add(["big.bin", "missing.txt", "folder", "empty.txt"].map(|n| from.join(n)));
    assert!(out.busy());
    let mut inbox = Inbox::new(to.clone());
    let mut pieces = 0;
    let saved = loop {
        let piece = Piece::decode(&out.next().expect("a piece").encode())?;
        pieces += 1;
        if let Some(saved) = inbox.take(piece)? {
            break saved;
        }
    };
    assert_eq!(
        pieces,
        1 + 3 + 1 + 1,
        "start, three chunks, the empty file, done"
    );
    assert_eq!(saved, [to.join("big (2).bin"), to.join("empty.txt")]);
    assert_eq!(fs::read(&saved[0])?, big);
    assert_eq!(fs::read(to.join("big.bin"))?, b"already here");
    assert!(out.next().is_none() && !out.busy() && !inbox.busy());
    assert_eq!(fs::read_dir(&to)?.count(), 3, "no part files left");
    fs::remove_dir_all(from)?;
    fs::remove_dir_all(to)?;
    Ok(())
}

#[test]
fn a_broken_transfer_leaves_nothing_behind() -> Result<()> {
    let to = scratch("broken");
    let mut inbox = Inbox::new(to.clone());
    let start = |size| Piece::Start {
        name: "x.bin".into(),
        size,
    };
    // The link drops halfway.
    inbox.take(start(10))?;
    inbox.take(Piece::Data(vec![1; 4]))?;
    assert!(inbox.busy());
    drop(inbox);
    assert_eq!(fs::read_dir(&to)?.count(), 0);
    // The sender gives up on one file and starts the next.
    let mut inbox = Inbox::new(to.clone());
    inbox.take(start(10))?;
    inbox.take(start(2))?;
    assert!(
        inbox.take(Piece::Data(vec![1; 3])).is_err(),
        "more than announced"
    );
    assert!(
        inbox.take(Piece::Data(vec![1; 2]))?.is_none(),
        "late data is ignored"
    );
    assert!(inbox.take(Piece::Done)?.is_none());
    assert_eq!(fs::read_dir(&to)?.count(), 0);
    fs::remove_dir_all(to)?;
    Ok(())
}
