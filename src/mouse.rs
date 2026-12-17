//! One mouse for both computers. Windows watches its own mouse. When the pointer is pushed past the
//! edge of the Windows screen, every move, click and scroll goes to the Mac until it comes back.
//! Everything here is plain arithmetic, so it is tested without touching a real pointer.

use anyhow::{Result, ensure};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event {
    /// The pointer arrives at the Mac's right or left edge, this far down the screen (0 to 1).
    Enter {
        right: bool,
        y: f32,
    },
    Move {
        x: i32,
        y: i32,
    },
    /// 0 left, 1 right, 2 middle, 3 back, 4 forward.
    Button {
        button: u8,
        down: bool,
    },
    /// 120 units are one notch of the wheel. Positive is up and right.
    Wheel {
        x: i32,
        y: i32,
    },
    /// The pointer belongs to Windows again.
    Leave {
        y: f32,
    },
}
use Event::*;

pub const SIZE: usize = 9;
/// Most events one message may carry.
pub const MOST: usize = 512;
const FULL: f32 = 65535.;
/// Leaves the close button of a maximised window usable when the Mac is on that side.
const CORNER: i32 = 40;

impl Event {
    pub fn encode(self) -> [u8; SIZE] {
        let part = |y: f32| (y.clamp(0., 1.) * FULL) as i32;
        let (tag, a, b) = match self {
            Enter { right, y } => (1, right as i32, part(y)),
            Move { x, y } => (2, x, y),
            Button { button, down } => (3, button as i32, down as i32),
            Wheel { x, y } => (4, x, y),
            Leave { y } => (5, 0, part(y)),
        };
        let mut out = [tag; SIZE];
        out[1..5].copy_from_slice(&a.to_be_bytes());
        out[5..].copy_from_slice(&b.to_be_bytes());
        out
    }

    pub fn decode(raw: &[u8]) -> Result<Self> {
        ensure!(raw.len() == SIZE, "short mouse event");
        let a = i32::from_be_bytes(raw[1..5].try_into()?);
        let b = i32::from_be_bytes(raw[5..].try_into()?);
        let part = || -> Result<f32> {
            ensure!((0..=65535).contains(&b), "bad mouse position");
            Ok(b as f32 / FULL)
        };
        // No real mouse jumps this far at once.
        let near = |v: i32| v.clamp(-20_000, 20_000);
        Ok(match raw[0] {
            1 if matches!(a, 0 | 1) => Enter {
                right: a == 1,
                y: part()?,
            },
            2 => Move {
                x: near(a),
                y: near(b),
            },
            3 if (0..=4).contains(&a) && matches!(b, 0 | 1) => Button {
                button: a as u8,
                down: b == 1,
            },
            4 => Wheel {
                x: near(a),
                y: near(b),
            },
            5 => Leave { y: part()? },
            tag => anyhow::bail!("unknown mouse event {tag}"),
        })
    }
}

/// Adds an event, folding moves and scrolls together while the link is busy.
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub fn merge(queue: &mut Vec<Event>, event: Event) {
    let room = queue.len() < MOST;
    match (queue.last_mut(), event) {
        (Some(Move { x, y }), Move { x: dx, y: dy })
        | (Some(Wheel { x, y }), Wheel { x: dx, y: dy }) => {
            *x = x.saturating_add(dx);
            *y = y.saturating_add(dy);
        }
        _ if room => queue.push(event),
        _ => {}
    }
}

/// `area` is left, top, width and height of the whole Windows desktop. Windows reports where the
/// mouse wanted to go, so a push against the edge shows up as a position outside it.
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub fn crosses(x: i32, y: i32, area: [i32; 4], mac_on_right: bool) -> Option<f32> {
    let [left, top, width, height] = area;
    let past = if mac_on_right {
        x >= left + width
    } else {
        x < left
    };
    let down = y - top;
    (past && (CORNER..height).contains(&down)).then(|| down as f32 / height as f32)
}

#[derive(Debug, PartialEq)]
#[cfg_attr(windows, allow(dead_code))]
pub enum Step {
    At(f64, f64),
    Back(f32),
}

/// Moves the Mac pointer across `screens` (left, top, width, height). `right` is the edge that leads
/// back to Windows. A drag never leaves the Mac.
#[cfg_attr(windows, allow(dead_code))]
pub fn step(at: [f64; 2], by: [i32; 2], screens: &[[f64; 4]], right: bool, dragging: bool) -> Step {
    let [x, y] = [at[0] + by[0] as f64, at[1] + by[1] as f64];
    let inside = |s: &&[f64; 4], x: f64, y: f64| {
        x >= s[0] && x < s[0] + s[2] && y >= s[1] && y < s[1] + s[3]
    };
    if screens.iter().any(|s| inside(&s, x, y)) {
        return Step::At(x, y);
    }
    let Some(s) = screens
        .iter()
        .find(|s| inside(s, at[0], at[1]))
        .or(screens.first())
    else {
        return Step::Back(0.5);
    };
    let past = if right { x >= s[0] + s[2] } else { x < s[0] };
    if past && !dragging {
        return Step::Back(((y - s[1]) / s[3]).clamp(0., 1.) as f32);
    }
    Step::At(
        x.clamp(s[0], s[0] + s[2] - 1.),
        y.clamp(s[1], s[1] + s[3] - 1.),
    )
}

#[test]
fn events_survive_the_trip_and_bad_ones_are_refused() {
    for event in [
        Enter {
            right: false,
            y: 1.,
        },
        Enter { right: true, y: 0. },
        Move { x: -7, y: 1200 },
        Button {
            button: 4,
            down: true,
        },
        Button {
            button: 0,
            down: false,
        },
        Wheel { x: 0, y: -120 },
        Leave { y: 1. },
    ] {
        assert_eq!(Event::decode(&event.encode()).unwrap(), event);
    }
    assert_eq!(
        Event::decode(
            &Move {
                x: i32::MIN,
                y: i32::MAX
            }
            .encode()
        )
        .unwrap(),
        Move {
            x: -20_000,
            y: 20_000
        }
    );
    for bad in [
        [0; SIZE],
        [9; SIZE],
        [1, 0, 0, 0, 2, 0, 0, 0, 0],
        [1, 0, 0, 0, 1, 0xff, 0, 0, 0],
        [3, 0, 0, 0, 5, 0, 0, 0, 1],
        [3, 0, 0, 0, 1, 0, 0, 0, 2],
    ] {
        assert!(Event::decode(&bad).is_err(), "{bad:?}");
    }
    assert!(Event::decode(&[2; 4]).is_err());
}

#[test]
fn moves_fold_together_but_never_across_a_click() {
    let click = Button {
        button: 0,
        down: true,
    };
    let mut queue = Vec::new();
    for event in [
        Move { x: 1, y: 2 },
        Move { x: 3, y: -5 },
        click,
        Move { x: 10, y: 0 },
        Wheel { x: 0, y: 120 },
        Wheel { x: 0, y: 120 },
    ] {
        merge(&mut queue, event);
    }
    assert_eq!(
        queue,
        [
            Move { x: 4, y: -3 },
            click,
            Move { x: 10, y: 0 },
            Wheel { x: 0, y: 240 }
        ]
    );
    for _ in 0..2 * MOST {
        merge(&mut queue, click);
    }
    assert_eq!(queue.len(), MOST);
}

#[test]
fn only_a_push_past_the_chosen_edge_crosses() {
    let screen = [0, 0, 1920, 1080];
    assert_eq!(crosses(1919, 540, screen, true), None);
    assert_eq!(crosses(1920, 540, screen, true), Some(0.5));
    assert_eq!(crosses(-1, 540, screen, true), None);
    assert_eq!(crosses(-1, 540, screen, false), Some(0.5));
    assert_eq!(crosses(1925, 10, screen, true), None, "close button corner");
    assert_eq!(crosses(1925, 1080, screen, true), None);
    // A second Windows monitor to the left moves the edge with it.
    assert_eq!(crosses(-1, 540, [-1280, 0, 3200, 1080], false), None);
    assert_eq!(
        crosses(-1281, 540, [-1280, 0, 3200, 1080], false),
        Some(0.5)
    );
}

#[test]
fn the_mac_pointer_stays_on_screen_and_goes_back_at_one_edge() {
    let one = [[0., 0., 1512., 982.]];
    assert_eq!(
        step([10., 10.], [5, 6], &one, false, false),
        Step::At(15., 16.)
    );
    assert_eq!(
        step([3., 491.], [-4, 0], &one, false, false),
        Step::Back(0.5)
    );
    assert_eq!(
        step([3., 491.], [-4, 0], &one, false, true),
        Step::At(0., 491.),
        "a drag stays"
    );
    assert_eq!(
        step([1500., 980.], [50, 50], &one, false, false),
        Step::At(1511., 981.)
    );
    assert_eq!(
        step([1500., 491.], [50, 0], &one, true, false),
        Step::Back(0.5)
    );
    let two = [[0., 0., 1512., 982.], [1512., 0., 1920., 1080.]];
    assert_eq!(
        step([1500., 100.], [50, 0], &two, false, false),
        Step::At(1550., 100.)
    );
    assert_eq!(step([0., 0.], [1, 1], &[], false, false), Step::Back(0.5));
}
