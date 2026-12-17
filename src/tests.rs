use super::*;
use std::cell::{Cell, RefCell};

#[test]
fn a_card_shows_one_tidy_line() {
    assert_eq!(preview("  two\n\tlines   here "), "two lines here");
    assert_eq!(preview("नमस्ते 🦀"), "नमस्ते 🦀");
    let long = preview(&"ab ".repeat(100));
    assert_eq!(long.chars().count(), 120);
    assert!(long.ends_with('…'));
}

#[test]
fn only_new_text_from_the_other_side_makes_a_card() {
    let mut bridge = Bridge::default();
    assert!(!bridge.incoming(String::new()));
    assert!(bridge.incoming("from the other laptop".to_owned()));
    // Something copied here and not yet sent wins over what arrives meanwhile.
    bridge = Bridge {
        text: "copied here".to_owned(),
        pending: true,
    };
    assert!(!bridge.incoming("late".to_owned()));
    assert_eq!(bridge.outgoing(), "copied here");
}

#[test]
fn windows_shortcuts_change_as_a_pair() {
    assert_eq!(windows_shortcuts(false), ["Ctrl+Alt+C", "Ctrl+Alt+V"]);
    assert_eq!(
        windows_shortcuts(true),
        ["Ctrl+Alt+Shift+C", "Ctrl+Alt+Shift+V"]
    );
}

#[derive(Default)]
struct Fake {
    count: Cell<u64>,
    value: RefCell<String>,
}
impl Clipboard for Fake {
    type Backup = String;
    fn save(&self) -> Result<Self::Backup> {
        self.read()
    }
    fn restore(&self, expected: u64, backup: String) -> Result<()> {
        if self.version() == expected {
            self.write(expected, &backup)?;
        }
        Ok(())
    }
    fn version(&self) -> u64 {
        self.count.get()
    }
    fn read(&self) -> Result<String> {
        Ok(self.value.borrow().clone())
    }
    fn write(&self, expected: u64, text: &str) -> Result<u64> {
        assert_eq!(expected, self.version());
        self.value.replace(text.to_owned());
        self.count.set(expected + 1);
        Ok(expected + 1)
    }
}

#[test]
fn only_explicit_shortcuts_share_text() -> Result<()> {
    let local = Fake::default();
    let session = Session::default();
    local.write(0, "ordinary local text")?;
    assert!(session.lock().unwrap().outgoing().is_empty());
    perform(&session, &local, Action::Copy, || {
        local.write(local.version(), "chosen selection")?;
        Ok(())
    })?;
    assert_eq!(local.read()?, "ordinary local text");
    assert_eq!(session.lock().unwrap().outgoing(), "chosen selection");
    session.lock().unwrap().incoming("remote text".to_owned());
    assert!(session.lock().unwrap().outgoing().is_empty());
    assert_eq!(local.read()?, "ordinary local text");
    perform(&session, &local, Action::Paste, || {
        assert_eq!(local.read()?, "remote text");
        Ok(())
    })?;
    assert_eq!(local.read()?, "ordinary local text");
    assert!(Bridge::default().text.is_empty());
    Ok(())
}

#[test]
fn failed_copy_and_concurrent_paste_preserve_local_text() -> Result<()> {
    let board = Fake::default();
    board.write(0, "not for sharing")?;
    assert!(copy_selection(&board, || Ok(())).is_err());
    assert!(
        copy_selection(&board, || {
            board.write(board.version(), "")?;
            Ok(())
        })
        .is_err()
    );
    assert_eq!(board.read()?, "not for sharing");
    paste_selection(&board, "from bridge", || {
        board.write(board.version(), "newer copy")?;
        Ok(())
    })?;
    assert_eq!(board.read()?, "newer copy");
    Ok(())
}

#[test]
fn frames_are_bounded_and_preserve_utf8() -> Result<()> {
    for text in ["", "हैलो · 🦀\n\tαβ", &"a".repeat(LIMIT)] {
        let mut bytes = Vec::new();
        for piece in [
            None,
            Some(Piece::Done),
            Some(Piece::Data(vec![7; files::CHUNK])),
        ] {
            let frame = Frame {
                text: text.to_owned(),
                events: vec![Event::Move { x: 3, y: -4 }, Event::Leave { y: 0. }],
                piece,
                waited: 1234,
            };
            frame.write(&mut bytes)?;
            assert_eq!(Frame::read(&mut bytes.as_slice())?, frame);
            bytes.clear();
        }
    }
    // Text length, event count, piece length and waiting time, then the three parts.
    let head = |text: u32, events: u16, piece: u32| {
        [
            &text.to_be_bytes()[..],
            &events.to_be_bytes(),
            &piece.to_be_bytes(),
            &[0; 4],
        ]
        .concat()
    };
    for bad in [
        head(u32::MAX, 0, 0),
        [head(1, 0, 0), vec![0xff]].concat(),
        [head(1, 0, 0), vec![0]].concat(),
        [head(2, 0, 0), vec![65]].concat(),
        head(0, u16::MAX, 0),
        [head(0, 1, 0), vec![2, 0, 0]].concat(),
        [head(0, 1, 0), vec![77, 0, 0, 0, 0, 0, 0, 0, 0]].concat(),
        head(0, 0, u32::MAX),
        [head(0, 0, 1), vec![9]].concat(),
        head(0, 0, 0)[..13].to_vec(),
    ] {
        assert!(Frame::read(&mut bad.as_slice()).is_err(), "{bad:?}");
    }
    let crowd = Frame {
        events: vec![Event::Leave { y: 0. }; mouse::MOST + 1],
        ..Frame::default()
    };
    assert!(crowd.write(&mut Vec::new()).is_err());
    Ok(())
}
