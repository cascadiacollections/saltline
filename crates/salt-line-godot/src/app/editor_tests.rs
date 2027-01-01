//! The map editor driven as the node drives it: taps on the buttons the
//! last frame drew, drags on the ground, keys, and the effects carried out
//! by a small stand-in for the adapter (DESIGN §13.11). The slot file and
//! the draft as a crash would leave them are `disk_tests`'s.

use super::editor::{Page, Purpose, RowAct};
use super::*;
use crate::editor::{Severity, Stamp, Tool, BLANK_HEIGHT};
use crate::input::{Ed, Event, Intents, Key, Pad};
use crate::render::{self, Art, Cache};
use crate::touch::Button;
use pretty_assertions::assert_eq;
use salt_line_sim::layout::Problem;
use salt_line_sim::layout::{height_steps, Layout, WindSpec, LAYOUT_WIDTH, MIN_GUN_GAP};

const FRAME: f64 = 1.0 / 60.0;
const WINDOW: (i32, i32) = (1280, 720);
/// A Pixel held landscape: a buffer of 400.
const WIDE: (i32, i32) = (2400, 1080);

/// What the adapter keeps for these tests: the files the editor writes,
/// what was put on the clipboard, and what PASTE will read from it.
#[derive(Default)]
struct Node {
    window: (i32, i32),
    layouts: Option<String>,
    draft: Option<String>,
    draft_writes: usize,
    copied: Vec<String>,
    clipboard: String,
    /// Slot-file writes fail, as on a full disk.
    full: bool,
}

impl Node {
    fn idle(&self) -> Intents {
        Intents {
            window: self.window,
            today: 20_000,
            ..Intents::default()
        }
    }

    fn apply(&mut self, g: &mut Game, fx: Vec<Effect>) {
        for e in fx {
            match e {
                Effect::Store(Store::Layouts { text, why }) => {
                    let ok = !self.full;
                    if ok {
                        self.layouts = Some(text.clone());
                    }
                    let more = g.stored(Store::Layouts { text, why }, ok);
                    self.apply(g, more);
                }
                Effect::DraftFile(DraftFile::Write(t)) => {
                    self.draft = Some(t);
                    self.draft_writes += 1;
                }
                Effect::DraftFile(DraftFile::Discard) => self.draft = None,
                Effect::Clipboard(t) => self.copied.push(t),
                Effect::ReadClipboard => {
                    let text = self.clipboard.clone();
                    let more = g.pasted(&text);
                    self.apply(g, more);
                }
                _ => {}
            }
        }
    }

    fn tick(&mut self, g: &mut Game, i: Intents) {
        let fx = g.tick(FRAME, &i);
        self.apply(g, fx);
    }

    fn frames(&mut self, g: &mut Game, n: usize) {
        for _ in 0..n {
            let i = self.idle();
            self.tick(g, i);
        }
    }

    fn key(&mut self, g: &mut Game, key: Key) {
        let i = Intents {
            events: vec![Event::key(key)],
            keys_held: vec![key],
            ..self.idle()
        };
        self.tick(g, i);
        self.frames(g, 1);
    }

    fn shift_key(&mut self, g: &mut Game, key: Key) {
        let i = Intents {
            events: vec![Event::key(key)],
            keys_held: vec![key, Key::Shift],
            ..self.idle()
        };
        self.tick(g, i);
        self.frames(g, 1);
    }

    fn pad(&mut self, g: &mut Game, pad: Pad) {
        let i = Intents {
            pads: vec![pad],
            pads_held: vec![pad],
            ..self.idle()
        };
        self.tick(g, i);
        self.frames(g, 1);
    }

    fn typed(&mut self, g: &mut Game, text: &str) {
        for c in text.chars() {
            let i = Intents {
                events: vec![Event::Key {
                    key: None,
                    typed: Some(Typed::Char(c)),
                }],
                ..self.idle()
            };
            self.tick(g, i);
        }
    }

    /// Draw the frame as the node does and hand its buttons back.
    fn draw(&mut self, g: &mut Game) -> Vec<Button> {
        let mut canvas = crate::raster::Canvas::new(g.display.buffer_w, g.display.buffer_h);
        let mut buttons = Vec::new();
        render::frame(
            g,
            &Art::default(),
            &mut canvas,
            &mut buttons,
            &mut Cache::default(),
        );
        g.set_buttons(&buttons);
        buttons
    }

    /// Wait out the touch settle a page change starts, then tap the button
    /// for `action` that the frame on screen drew.
    fn tap(&mut self, g: &mut Game, action: Action) {
        self.frames(g, 20);
        let buttons = self.draw(g);
        let b = buttons
            .iter()
            .find(|b| b.action == action)
            .unwrap_or_else(|| panic!("no {action:?} on screen: {:?}", buttons));
        let (x, y) = (
            b.rect.x as f32 + b.rect.w as f32 / 2.0,
            b.rect.y as f32 + b.rect.h as f32 / 2.0,
        );
        let down = Intents {
            events: vec![
                Event::FingerDown { index: 0, x, y },
                Event::FingerUp { index: 0 },
            ],
            ..self.idle()
        };
        self.tick(g, down);
        self.frames(g, 1);
    }

    fn ed(&mut self, g: &mut Game, ed: Ed) {
        self.tap(g, Action::Edit(ed));
    }

    /// The row on a start page or menu that does `act`.
    fn row(&mut self, g: &mut Game, act: RowAct) {
        let i = g
            .editor_rows()
            .iter()
            .position(|r| r.0 == act)
            .unwrap_or_else(|| panic!("no {act:?} row"));
        self.ed(g, Ed::Row(i as u8));
    }

    /// A finger down at `from`, moved through `to`, and up.
    fn drag(&mut self, g: &mut Game, from: (f32, f32), to: &[(f32, f32)]) {
        self.frames(g, 20);
        self.draw(g);
        let down = Intents {
            events: vec![Event::FingerDown {
                index: 0,
                x: from.0,
                y: from.1,
            }],
            ..self.idle()
        };
        self.tick(g, down);
        for &(x, y) in to {
            let moved = Intents {
                events: vec![Event::FingerMoved { index: 0, x, y }],
                ..self.idle()
            };
            self.tick(g, moved);
        }
        let up = Intents {
            events: vec![Event::FingerUp { index: 0 }],
            ..self.idle()
        };
        self.tick(g, up);
        self.frames(g, 1);
    }
}

/// A touchscreen game at the pre-match screen.
fn setup(window: (i32, i32)) -> (Game, Node) {
    let mut g = Game::new(false, Save::default());
    g.input.touch_active = true;
    g.fit_display(window, (0, 0));
    g.take_effects();
    let mut node = Node {
        window,
        ..Node::default()
    };
    g.open_versus_setup();
    node.frames(&mut g, 2);
    (g, node)
}

/// A touchscreen game in the editor on a blank draft.
fn blank() -> (Game, Node) {
    let (mut g, mut node) = setup(WINDOW);
    node.ed(&mut g, Ed::MakeMap);
    node.row(&mut g, RowAct::Blank);
    assert_eq!(g.editor.page, Page::Edit);
    (g, node)
}

fn layout(g: &Game) -> &Layout {
    g.editor.ed.as_ref().expect("a draft").layout()
}

/// The screen row `units` above the blank ground.
fn above_ground(units: f32) -> f32 {
    179.0 - BLANK_HEIGHT as f32 - units
}

// ------------------------------------------------------------- the way in

#[test]
fn make_map_opens_the_editor_at_the_layout_width_and_back_out() {
    let (mut g, mut node) = setup(WIDE);
    assert_eq!(g.display.buffer_w, 400);
    node.ed(&mut g, Ed::MakeMap);
    assert_eq!(g.mode, Mode::Editor);
    assert_eq!(g.editor.page, Page::Start, "no draft yet");
    node.frames(&mut g, 3);
    assert_eq!(g.display.buffer_w, LAYOUT_WIDTH as i32, "320, letterboxed");
    node.row(&mut g, RowAct::Leave);
    assert_eq!(g.mode, Mode::VersusSetup);
    node.frames(&mut g, 3);
    assert_eq!(g.display.buffer_w, 400, "the device's width again");
    // With keys: E.
    g.input.touch_active = false;
    node.key(&mut g, Key::E);
    assert_eq!(g.mode, Mode::Editor);
    node.key(&mut g, Key::Escape);
    assert_eq!(g.mode, Mode::VersusSetup);
    // With a controller: X, and B back out.
    node.pad(&mut g, Pad::X);
    assert_eq!(g.mode, Mode::Editor);
    node.pad(&mut g, Pad::B);
    assert_eq!(g.mode, Mode::VersusSetup);
}

// ---------------------------------------------------------------- editing

#[test]
fn a_drag_sculpts_and_undo_and_redo_take_it_back_by_tap_and_key() {
    let (mut g, mut node) = blank();
    let flat = layout(&g).clone();
    let writes = node.draft_writes;
    node.drag(
        &mut g,
        (100.0, above_ground(0.0)),
        &[(100.0, above_ground(10.0)), (100.0, above_ground(25.0))],
    );
    let hill = layout(&g).clone();
    assert_eq!(hill.heights[100], height_steps(BLANK_HEIGHT + 25.0));
    assert_eq!(hill.asymmetry(), 0.0, "MIRROR is on for a blank map");
    assert_eq!(
        node.draft_writes,
        writes + 1,
        "written once, as the finger lifted"
    );
    assert_eq!(
        node.draft.as_deref(),
        crate::layouts_file::SavedDraft {
            draft: g.editor.ed.as_ref().unwrap().draft.clone(),
            mirror: true
        }
        .to_line()
        .as_deref()
    );
    node.ed(&mut g, Ed::Undo);
    assert_eq!(layout(&g), &flat);
    node.ed(&mut g, Ed::Redo);
    assert_eq!(layout(&g), &hill);
    g.input.touch_active = false;
    node.key(&mut g, Key::Z);
    assert_eq!(layout(&g), &flat);
    node.key(&mut g, Key::Y);
    assert_eq!(layout(&g), &hill);
}

#[test]
fn stamp_and_mirror_by_keys_and_a_controller() {
    let (mut g, mut node) = blank();
    g.input.touch_active = false;
    // ] twice: SCULPT, SMOOTH, STAMP.
    node.key(&mut g, Key::BracketRight);
    node.key(&mut g, Key::BracketRight);
    assert_eq!(g.editor.ed.as_ref().unwrap().tool, Tool::Stamp);
    node.key(&mut g, Key::Period);
    assert_eq!(g.editor.ed.as_ref().unwrap().stamp, Stamp::Chasm);
    // The cursor out to column 80, five at a time with shift.
    let start = g.editor.ed.as_ref().unwrap().cursor;
    for _ in 0..10 {
        node.shift_key(&mut g, Key::Right);
    }
    assert_eq!(g.editor.ed.as_ref().unwrap().cursor, start + 50);
    node.key(&mut g, Key::Enter);
    assert!(layout(&g).heights[start as usize + 50] < height_steps(BLANK_HEIGHT));
    assert_eq!(layout(&g).asymmetry(), 0.0);
    // MIRROR off, and the next stamp is one side's alone.
    node.key(&mut g, Key::I);
    assert!(!g.editor.ed.as_ref().unwrap().mirror);
    node.key(&mut g, Key::Left);
    node.key(&mut g, Key::Enter);
    assert!(layout(&g).asymmetry() > 0.0);
    // A controller: LB back to SMOOTH, the d-pad to the chasm's wall, A
    // smooths it.
    node.pad(&mut g, Pad::LeftShoulder);
    assert_eq!(g.editor.ed.as_ref().unwrap().tool, Tool::Smooth);
    for _ in 0..16 {
        node.pad(&mut g, Pad::DpadLeft);
    }
    let before = layout(&g).clone();
    node.pad(&mut g, Pad::A);
    assert_ne!(layout(&g), &before);
}

#[test]
fn the_guns_stop_at_their_limits_and_the_verdict_follows() {
    let (mut g, mut node) = blank();
    node.ed(&mut g, Ed::Tool(Tool::Guns));
    node.drag(&mut g, (30.0, 140.0), &[(200.0, 140.0), (300.0, 140.0)]);
    let guns = layout(&g).guns.clone();
    assert!(guns[1] - guns[0] >= MIN_GUN_GAP, "{guns:?}");
    assert_eq!(guns[0] as usize + guns[1] as usize, LAYOUT_WIDTH - 1);
    assert!(g.editor.ed.as_ref().unwrap().verdict.playable());
    // MIRROR off, the right gun dragged alone: not mirror images, so the
    // verdict blocks and SAVE refuses with the words on the status line.
    node.ed(&mut g, Ed::Mirror);
    node.drag(&mut g, (guns[1] as f32, 140.0), &[(290.0, 140.0)]);
    let v = &g.editor.ed.as_ref().unwrap().verdict;
    assert!(v
        .problems
        .iter()
        .any(|(p, s)| *p == Problem::GunsNotMirrored && *s == Severity::Block));
    node.ed(&mut g, Ed::Menu);
    node.row(&mut g, RowAct::Save);
    assert_eq!(
        g.editor.page,
        Page::Menu,
        "no slot list for a map that fails"
    );
    assert_eq!(g.status, "CAN'T SAVE: GUNS NOT MIRRORED");
}

#[test]
fn wind_name_and_test_fire() {
    let (mut g, mut node) = blank();
    node.ed(&mut g, Ed::Tool(Tool::Wind));
    node.ed(&mut g, Ed::WindMode(crate::editor::WindMode::Fixed));
    node.ed(&mut g, Ed::WindDown);
    assert_eq!(layout(&g).wind, WindSpec::Fixed(2400));
    // NAME, typed on keys.
    node.ed(&mut g, Ed::Menu);
    node.row(&mut g, RowAct::Name);
    assert_eq!(g.editor.page, Page::Name);
    node.typed(&mut g, "hill 9");
    assert_eq!(g.editor.text, "HILL9", "keypad characters only");
    let enter = Intents {
        events: vec![Event::Key {
            key: Some(Key::Enter),
            typed: Some(Typed::Enter),
        }],
        ..node.idle()
    };
    node.tick(&mut g, enter);
    assert_eq!(g.editor.page, Page::Edit);
    assert_eq!(layout(&g).name.as_str(), "HILL9");
    // TEST FIRE: calm and the fixed wind both ways; craters stay in the
    // test only.
    let before = layout(&g).clone();
    node.ed(&mut g, Ed::Test);
    assert_eq!(g.editor.page, Page::Test);
    let t = g.editor.test.as_ref().unwrap();
    assert_eq!(t.winds, vec![-2400, 0, 2400]);
    assert_eq!(t.wind(), 0, "starts calm");
    assert!(t.count() >= salt_line_sim::MIN_SOLUTIONS);
    // Aim a shot the gate found, and fire it.
    let shot = {
        let s = &t.screen;
        crate::versus::shots_at(
            &crate::versus::frame_for(s, crate::versus::Side::Left),
            crate::versus::target_in_frame(s, crate::versus::Side::Left),
            &salt_line_sim::modifiers::Loadout::new(),
            crate::versus::HIT_REACH,
            1,
        )[0]
    };
    (g.play.angle_ticks, g.play.power_ticks) = (shot.angle_ticks, shot.power_ticks);
    node.ed(&mut g, Ed::TestWind);
    assert_eq!(g.editor.test.as_ref().unwrap().wind(), 2400);
    node.ed(&mut g, Ed::TestWind);
    assert_eq!(g.editor.test.as_ref().unwrap().wind(), -2400);
    node.ed(&mut g, Ed::TestWind);
    g.input.touch_active = false;
    node.key(&mut g, Key::Space);
    assert!(g.editor.testing_in_flight());
    assert!(!g.idle(), "a test shot is drawn at the full frame rate");
    for _ in 0..600 {
        if !g.editor.testing_in_flight() {
            break;
        }
        node.frames(&mut g, 1);
    }
    let t = g.editor.test.as_ref().unwrap();
    assert_eq!(t.last.map(|l| l.1), Some(VersusCall::Hit));
    // A short lob from the other gun digs a crater, in the test's ground.
    node.key(&mut g, Key::Comma);
    assert_eq!(
        g.editor.test.as_ref().unwrap().side,
        crate::versus::Side::Right
    );
    (g.play.angle_ticks, g.play.power_ticks) = (1400, 330);
    node.key(&mut g, Key::Space);
    for _ in 0..600 {
        if !g.editor.testing_in_flight() {
            break;
        }
        node.frames(&mut g, 1);
    }
    let t = g.editor.test.as_ref().unwrap();
    assert_eq!(t.last.map(|l| l.1), Some(VersusCall::Miss));
    assert!(t.screen.field.scar.iter().any(|&s| s != 0.0), "a crater");
    node.key(&mut g, Key::Escape);
    assert_eq!(g.editor.page, Page::Edit);
    assert!(g.editor.test.is_none());
    assert_eq!(layout(&g), &before, "the craters were the test's alone");
}

/// A run of WIND presses, or a NAME, is one undo step (§13.11), but only
/// the presses in a row: two runs with another page between them (TEST
/// FIRE, the menu) are two steps, so UNDO takes back the last one only.
#[test]
fn a_run_of_edits_ends_when_the_editing_screen_is_left() {
    let (mut g, mut node) = blank();
    node.ed(&mut g, Ed::Tool(Tool::Wind));
    node.ed(&mut g, Ed::WindMode(crate::editor::WindMode::Fixed));
    node.ed(&mut g, Ed::WindDown);
    assert_eq!(layout(&g).wind, WindSpec::Fixed(2400));
    // Try it, and come back for another press.
    node.ed(&mut g, Ed::Test);
    node.ed(&mut g, Ed::Back);
    assert_eq!(g.editor.page, Page::Edit);
    node.ed(&mut g, Ed::WindDown);
    assert_eq!(layout(&g).wind, WindSpec::Fixed(2300));
    node.ed(&mut g, Ed::Undo);
    assert_eq!(
        layout(&g).wind,
        WindSpec::Fixed(2400),
        "UNDO takes back the press after the test, not the run before it"
    );

    // Named, then renamed: UNDO brings back the first name.
    let enter = Intents {
        events: vec![Event::Key {
            key: Some(Key::Enter),
            typed: Some(Typed::Enter),
        }],
        ..node.idle()
    };
    for name in ["HILL", "PEAK"] {
        node.ed(&mut g, Ed::Menu);
        node.row(&mut g, RowAct::Name);
        g.editor.text.clear();
        node.typed(&mut g, name);
        node.tick(&mut g, enter.clone());
        assert_eq!(layout(&g).name.as_str(), name);
    }
    node.ed(&mut g, Ed::Undo);
    assert_eq!(layout(&g).name.as_str(), "HILL");
}

// ----------------------------------------------------------------- slots

#[test]
fn save_open_overwrite_delete_and_their_undo() {
    let (mut g, mut node) = blank();
    node.drag(
        &mut g,
        (150.0, above_ground(0.0)),
        &[(150.0, above_ground(20.0))],
    );
    assert!(node.draft.is_some());
    node.ed(&mut g, Ed::Menu);
    node.row(&mut g, RowAct::Save);
    assert_eq!(g.editor.page, Page::Slots(Purpose::Save));
    node.ed(&mut g, Ed::Row(0));
    assert_eq!(g.status, "SAVED TO SLOT 1");
    assert_eq!(g.editor.page, Page::Edit, "back to the map");
    assert_eq!(node.draft, None, "the draft is cleared once saved");
    let first = g.layouts.slots.get(1).unwrap().code.clone();
    assert_eq!(Layout::from_code(&first).as_ref(), Ok(layout(&g)));
    assert!(node.layouts.as_deref().unwrap().contains(&first));
    // Saved and unchanged: leaving does not keep a draft.
    node.ed(&mut g, Ed::Menu);
    node.row(&mut g, RowAct::Leave);
    assert!(g.editor.ed.is_none());

    // Open it again from the start page, change it, save over its slot:
    // an overwrite, with an UNDO toast.
    node.ed(&mut g, Ed::MakeMap);
    node.row(&mut g, RowAct::Open);
    let rows = g.slot_rows(Purpose::Open);
    let slot_row = rows
        .iter()
        .position(|r| *r == super::editor::SlotRow::Slot(1))
        .unwrap();
    node.ed(&mut g, Ed::Row(slot_row as u8));
    node.ed(&mut g, Ed::Open);
    assert_eq!(g.editor.ed.as_ref().unwrap().draft.slot, Some(1));
    node.drag(
        &mut g,
        (60.0, above_ground(0.0)),
        &[(60.0, above_ground(-15.0))],
    );
    node.ed(&mut g, Ed::Menu);
    node.row(&mut g, RowAct::Save);
    let rows = g.slot_rows(Purpose::Save);
    assert_eq!(
        g.editor.list_sel,
        rows.iter()
            .position(|r| *r == super::editor::SlotRow::Slot(1))
            .unwrap(),
        "its own slot is chosen"
    );
    node.key(&mut g, Key::Enter);
    let second = g.layouts.slots.get(1).unwrap().code.clone();
    assert_ne!(second, first);
    assert_eq!(g.editor.toast.as_ref().unwrap().text, "SLOT 1 REPLACED");
    node.ed(&mut g, Ed::ToastUndo);
    assert_eq!(
        g.layouts.slots.get(1).unwrap().code,
        first,
        "UNDO put it back"
    );
    assert!(node.draft.is_some(), "and the change is a draft again");

    // Delete it from the slot list: gone, and back with UNDO.
    node.ed(&mut g, Ed::Menu);
    node.row(&mut g, RowAct::NewMap);
    node.row(&mut g, RowAct::Open);
    node.ed(&mut g, Ed::Row(slot_row as u8));
    node.ed(&mut g, Ed::Delete);
    assert!(g.layouts.slots.get(1).is_none());
    assert_eq!(g.editor.toast.as_ref().unwrap().text, "SLOT 1 DELETED");
    node.ed(&mut g, Ed::ToastUndo);
    assert_eq!(g.layouts.slots.get(1).unwrap().code, first);
}

/// A save in the same frame as an edit not yet on disk: the draft is not
/// written back after the save cleared it.
#[test]
fn a_save_is_not_followed_by_a_stale_draft() {
    let (mut g, mut node) = blank();
    node.drag(
        &mut g,
        (150.0, above_ground(0.0)),
        &[(150.0, above_ground(20.0))],
    );
    node.ed(&mut g, Ed::Menu);
    node.row(&mut g, RowAct::Save);
    // An edit the disk has not seen, then the save, in one frame: the
    // frame's draft write would land after the save cleared the file.
    g.editor.ed.as_mut().unwrap().set_name("LATE");
    g.input.touch_active = false;
    let enter = Intents {
        events: vec![Event::key(Key::Enter)],
        ..node.idle()
    };
    let fx = g.tick(FRAME, &enter);
    assert!(
        !fx.iter()
            .any(|e| matches!(e, Effect::DraftFile(DraftFile::Write(_)))),
        "{fx:?}"
    );
    node.apply(&mut g, fx);
    node.frames(&mut g, 2);
    assert_eq!(node.draft, None, "saved, so no draft");
    assert_eq!(g.layouts.slots.get(1).map(|e| e.slot), Some(1));
    assert_eq!(layout(&g).name.as_str(), "LATE");
}

/// A slot this build cannot read is shown but never saved over or deleted.
#[test]
fn a_newer_versions_slot_is_never_overwritten_or_deleted() {
    let (mut g, mut node) = blank();
    g.set_layouts(Some("layouts 1\nlayout 1 SLZZZZZZZZ\n"));
    node.ed(&mut g, Ed::Menu);
    node.row(&mut g, RowAct::Save);
    let rows = g.slot_rows(Purpose::Save);
    let at = rows
        .iter()
        .position(|r| *r == super::editor::SlotRow::Slot(1))
        .unwrap();
    node.ed(&mut g, Ed::Row(at as u8));
    assert_eq!(g.status, "THAT SLOT HOLDS A NEWER MAP - PICK ANOTHER");
    assert_eq!(g.layouts.slots.get(1).unwrap().code, "SLZZZZZZZZ");
    node.ed(&mut g, Ed::Back);
    node.row(&mut g, RowAct::NewMap);
    node.row(&mut g, RowAct::Open);
    let rows = g.slot_rows(Purpose::Open);
    let at = rows
        .iter()
        .position(|r| *r == super::editor::SlotRow::Slot(1))
        .unwrap();
    for _ in 0..at {
        g.input.touch_active = false;
        node.key(&mut g, Key::Down);
    }
    node.key(&mut g, Key::X);
    assert_eq!(g.layouts.slots.get(1).unwrap().code, "SLZZZZZZZZ");
    assert!(node.layouts.is_none(), "nothing written");
}

/// A slot file that could not be read at all is never written over.
#[test]
fn a_damaged_slot_file_is_never_written_over() {
    let (mut g, mut node) = blank();
    g.set_layouts(Some("layouts 1\nlayout 1 SL\0\0\0"));
    node.ed(&mut g, Ed::Menu);
    node.row(&mut g, RowAct::Save);
    node.ed(&mut g, Ed::Row(0));
    assert_eq!(g.status, "MAPS FILE IS DAMAGED - NOT WRITTEN");
    assert!(node.layouts.is_none());
}

#[test]
fn a_failed_slot_write_keeps_the_draft() {
    let (mut g, mut node) = blank();
    node.drag(
        &mut g,
        (150.0, above_ground(0.0)),
        &[(150.0, above_ground(20.0))],
    );
    node.full = true;
    node.ed(&mut g, Ed::Menu);
    node.row(&mut g, RowAct::Save);
    node.ed(&mut g, Ed::Row(0));
    assert_eq!(g.status, "MAP NOT SAVED - DRAFT KEPT");
    assert!(
        g.layouts.slots.entries.is_empty(),
        "memory follows the disk"
    );
    assert!(node.draft.is_some());
    assert!(g.editor.unsaved());
}

#[test]
fn discarding_a_map_can_be_undone_until_the_editor_is_left() {
    let (mut g, mut node) = blank();
    node.drag(
        &mut g,
        (150.0, above_ground(0.0)),
        &[(150.0, above_ground(20.0))],
    );
    let made = layout(&g).clone();
    let on_disk = node.draft.clone();
    assert!(on_disk.is_some());
    node.ed(&mut g, Ed::Menu);
    node.row(&mut g, RowAct::Discard);
    assert_eq!(g.editor.page, Page::Start);
    assert!(g.editor.ed.is_none());
    assert_eq!(node.draft, on_disk, "kept on disk while UNDO is offered");
    node.ed(&mut g, Ed::ToastUndo);
    assert_eq!(layout(&g), &made);
    assert_eq!(node.draft, on_disk);
    assert!(g.editor.ed.as_ref().unwrap().can_undo(), "history and all");

    // Discarded again, then a new map: the toast goes with the first edit,
    // so no UNDO from before can take the new map away.
    node.ed(&mut g, Ed::Menu);
    node.row(&mut g, RowAct::Discard);
    assert!(g.editor.toast.is_some());
    node.row(&mut g, RowAct::Blank);
    assert!(
        g.editor.toast.is_none(),
        "a new map ends the discard's UNDO"
    );
    node.drag(
        &mut g,
        (90.0, above_ground(0.0)),
        &[(90.0, above_ground(12.0))],
    );
    assert_ne!(node.draft, on_disk, "the new map is the draft now");

    // Discarded and the editor left: only now is the file cleared.
    node.ed(&mut g, Ed::Menu);
    node.row(&mut g, RowAct::Discard);
    assert!(node.draft.is_some());
    node.row(&mut g, RowAct::Leave);
    assert_eq!(node.draft, None);
}

/// A finger still down as the app is paused: the stroke is ended and the
/// draft written at once, for a phone that never gives the app another
/// frame.
#[test]
fn a_stroke_under_a_finger_is_kept_when_the_app_is_paused() {
    let (mut g, mut node) = blank();
    node.frames(&mut g, 20);
    node.draw(&mut g);
    let x = 120.0;
    let down = Intents {
        events: vec![Event::FingerDown {
            index: 0,
            x,
            y: above_ground(0.0),
        }],
        ..node.idle()
    };
    node.tick(&mut g, down);
    let moved = Intents {
        events: vec![Event::FingerMoved {
            index: 0,
            x,
            y: above_ground(18.0),
        }],
        ..node.idle()
    };
    node.tick(&mut g, moved);
    assert!(g.editor.ed.as_ref().unwrap().stroking());
    let before = node.draft.clone();
    let fx = g.app_paused(&[]);
    node.apply(&mut g, fx);
    assert!(!g.editor.ed.as_ref().unwrap().stroking());
    assert_ne!(node.draft, before, "the stroke reached the disk");
    assert!(node
        .draft
        .as_deref()
        .unwrap()
        .contains(&layout(&g).to_code().unwrap()));
}

/// A second finger on UNDO while the first is still dragging: the stroke
/// is taken back once, and not begun again from where the finger went
/// down.
#[test]
fn undo_during_a_drag_takes_the_stroke_back_once() {
    let (mut g, mut node) = blank();
    let flat = layout(&g).clone();
    node.frames(&mut g, 20);
    let buttons = node.draw(&mut g);
    let undo = buttons
        .iter()
        .find(|b| b.action == Action::Edit(Ed::Undo))
        .unwrap()
        .rect;
    let steps = [
        vec![Event::FingerDown {
            index: 0,
            x: 100.0,
            y: above_ground(0.0),
        }],
        vec![Event::FingerMoved {
            index: 0,
            x: 100.0,
            y: above_ground(15.0),
        }],
        vec![
            Event::FingerDown {
                index: 1,
                x: undo.x as f32 + 4.0,
                y: undo.y as f32 + 4.0,
            },
            Event::FingerUp { index: 1 },
        ],
        vec![Event::FingerMoved {
            index: 0,
            x: 100.0,
            y: above_ground(20.0),
        }],
        vec![Event::FingerUp { index: 0 }],
    ];
    for events in steps {
        let i = Intents {
            events,
            ..node.idle()
        };
        node.tick(&mut g, i);
    }
    node.frames(&mut g, 2);
    assert_eq!(layout(&g), &flat, "the stroke was taken back, not redone");
    assert!(g.editor.ed.as_ref().unwrap().can_redo());
}

// ------------------------------------------------------------ the clipboard

/// PASTE from the menu changes the page outside a frame: the touches are
/// settled there too, so a quick second tap where the menu was cannot
/// land on the editing screen's UNDO and take the paste back.
#[test]
fn a_quick_tap_after_paste_cannot_undo_it() {
    let (mut g, mut node) = blank();
    let mut other = layout(&g).clone();
    other.heights[100] += 160;
    node.clipboard = other.to_code().unwrap();
    node.ed(&mut g, Ed::Menu);
    node.row(&mut g, RowAct::Paste);
    assert_eq!(g.editor.page, Page::Edit);
    assert_eq!(layout(&g), &other);
    // Straight away, a tap on UNDO as the editing screen draws it.
    let buttons = node.draw(&mut g);
    let undo = buttons
        .iter()
        .find(|b| b.action == Action::Edit(Ed::Undo))
        .unwrap()
        .rect;
    let tap = Intents {
        events: vec![
            Event::FingerDown {
                index: 3,
                x: undo.x as f32 + 4.0,
                y: undo.y as f32 + 4.0,
            },
            Event::FingerUp { index: 3 },
        ],
        ..node.idle()
    };
    node.tick(&mut g, tap);
    node.frames(&mut g, 2);
    assert_eq!(layout(&g), &other, "the paste stands");
}

/// A match resumed on a map that is no longer bundled or saved is checked
/// before it is offered for a rematch, not taken on trust.
#[test]
fn a_ground_neither_bundled_nor_saved_is_checked() {
    let (g, _) = setup(WINDOW);
    let mut pit = crate::custom::fork_duel(4, 0);
    for (c, h) in (288 - 19..).zip(&mut pit.heights[288 - 19..288 + 20]) {
        let floor = (276..303).contains(&c);
        *h = height_steps(if floor { 40.0 } else { 108.0 });
    }
    let pick = g.ground_for(&pit);
    assert_eq!(pick.source, super::editor::GroundSource::Other);
    assert!(!pick.playable, "checked, and found wanting");
    assert!(g.ground_for(&crate::custom::fork_duel(4, 0)).playable);
}

/// A match on a saved map, forked, the map changed and saved over its slot,
/// then BACK TO MATCH: the match goes on on the map it began on, and the
/// GROUND row (so the next match) is the slot as now saved, which the
/// player is told.
#[test]
fn a_map_saved_over_its_slot_mid_match_is_the_ground_for_a_rematch() {
    let (mut g, mut node) = setup(WINDOW);
    let before = crate::custom::fork_duel(4, 0);
    g.set_layouts(Some(&format!(
        "layouts 1\nlayout 2 {}\n",
        before.to_code().unwrap()
    )));
    let n = crate::custom::bundled::BUNDLED.len();
    for _ in 0..=n {
        node.ed(&mut g, Ed::GroundNext);
    }
    assert_eq!(g.versus.ground.as_ref().unwrap().layout, before);
    node.tap(&mut g, Action::Confirm);
    assert_eq!(g.mode, Mode::Versus);
    node.frames(&mut g, 20);
    g.input.touch_active = false;
    node.key(&mut g, Key::Escape);
    node.key(&mut g, Key::E);
    assert_eq!(g.editor.ed.as_ref().unwrap().draft.slot, Some(2));
    node.key(&mut g, Key::Up);
    let after = layout(&g).clone();
    assert_ne!(after, before);
    // SAVE, onto its own slot (chosen), then BACK TO MATCH.
    node.key(&mut g, Key::Escape);
    node.key(&mut g, Key::Down);
    node.key(&mut g, Key::Enter);
    node.key(&mut g, Key::Enter);
    assert_eq!(g.layouts.slots.get(2).unwrap().layout(), Ok(after.clone()));
    node.key(&mut g, Key::Escape);
    let leave = g
        .editor_rows()
        .iter()
        .position(|r| r.0 == RowAct::Leave)
        .unwrap();
    for _ in 0..leave {
        node.key(&mut g, Key::Down);
    }
    node.key(&mut g, Key::Enter);
    assert_eq!(g.mode, Mode::Versus);
    assert_eq!(
        g.versus.live.as_ref().unwrap().layout.as_ref(),
        Some(&before)
    );
    assert_eq!(g.versus.ground.as_ref().unwrap().layout, after);
    assert_eq!(g.status, "A REMATCH PLAYS THE MAP AS SAVED");
    // Quit, and the next match is on the map as saved.
    node.key(&mut g, Key::Escape);
    node.key(&mut g, Key::R);
    node.key(&mut g, Key::R);
    node.key(&mut g, Key::Num2);
    assert_eq!(g.mode, Mode::VersusSetup);
    node.key(&mut g, Key::Enter);
    assert_eq!(
        g.versus.live.as_ref().unwrap().layout.as_ref(),
        Some(&after)
    );
}

#[test]
fn copy_and_paste_a_code() {
    let (mut g, mut node) = blank();
    node.drag(
        &mut g,
        (150.0, above_ground(0.0)),
        &[(150.0, above_ground(20.0))],
    );
    let made = layout(&g).clone();
    node.ed(&mut g, Ed::Menu);
    node.row(&mut g, RowAct::Copy);
    assert_eq!(node.copied.last(), Some(&made.to_code().unwrap()));
    assert_eq!(g.status, "CODE COPIED");
    // Garbage on the clipboard: refused, the draft untouched.
    node.clipboard = "hello there".into();
    node.row(&mut g, RowAct::Paste);
    assert_eq!(g.status, "NOT A MAP CODE");
    assert_eq!(layout(&g), &made);
    // A replay's code: said where it goes.
    let run = crate::history::tests::finished_run(9, 320, 3);
    let replay = crate::history::Record::run(1, &run, false)
        .to_code()
        .unwrap();
    node.clipboard = format!("watch this {replay}");
    node.row(&mut g, RowAct::Paste);
    assert_eq!(g.status, "THAT IS A REPLAY CODE - PASTE IT IN REPLAYS");
    assert_eq!(layout(&g), &made);
    // A map's code in a chat message: words round it, wrapped, a
    // zero-width space and a byte order mark.
    let code = made.to_code().unwrap();
    let (a, b) = code.split_at(code.len() / 2);
    node.clipboard = format!("\u{FEFF}my map!\n{a}\u{200B}\n{b} enjoy");
    node.row(&mut g, RowAct::Paste);
    assert_eq!(g.status, "MAP PASTED");
    assert_eq!(layout(&g), &made);
}

/// A map code a newer build wrote is a map code: the note says to update,
/// as a newer slot or replay does, not that it is no map at all. Pasted bare
/// or in a chat message.
#[test]
fn a_newer_versions_map_code_says_so() {
    use salt_line_sim::layout::{CodeError, CODE_PREFIX, LAYOUT_FORMAT};
    let (mut g, mut node) = blank();
    let made = layout(&g).clone();
    let mut bytes = made.to_bytes().unwrap();
    bytes[0] = LAYOUT_FORMAT + 1;
    let newer = salt_line_sim::codec::frame(CODE_PREFIX, bytes);
    assert_eq!(
        Layout::from_code(&newer),
        Err(CodeError::Format(LAYOUT_FORMAT + 1))
    );
    node.ed(&mut g, Ed::Menu);
    for text in [newer.clone(), format!("try my map:\n{newer} enjoy")] {
        node.clipboard = text;
        node.row(&mut g, RowAct::Paste);
        assert_eq!(g.status, "THIS MAP IS FROM A NEWER VERSION");
        assert_eq!(layout(&g), &made);
    }
}

/// A code that reads but does not pass is loaded with its problems shown,
/// to be fixed, and UNDO puts the draft before it back.
#[test]
fn a_pasted_invalid_code_loads_with_its_problems() {
    let (mut g, mut node) = blank();
    let made = layout(&g).clone();
    let mut pit = made.clone();
    for (c, h) in (288 - 19..).zip(&mut pit.heights[288 - 19..288 + 20]) {
        let floor = (276..303).contains(&c);
        *h = height_steps(if floor { 40.0 } else { 108.0 });
    }
    node.clipboard = pit.to_code().unwrap();
    g.input.touch_active = false;
    node.key(&mut g, Key::P);
    assert_eq!(g.status, "MAP PASTED - IT HAS PROBLEMS");
    assert_eq!(layout(&g), &pit);
    let v = &g.editor.ed.as_ref().unwrap().verdict;
    assert!(!v.playable());
    assert!(v
        .problems
        .iter()
        .any(|(p, _)| matches!(p, Problem::Unsolvable { gun: 1, .. })));
    node.key(&mut g, Key::Z);
    assert_eq!(layout(&g), &made);
}

// ------------------------------------------------------------------ forks

#[test]
fn fork_a_seed_on_the_keypad() {
    let (mut g, mut node) = setup(WINDOW);
    node.ed(&mut g, Ed::MakeMap);
    node.row(&mut g, RowAct::ForkSeed);
    assert_eq!(g.editor.page, Page::Seed);
    for c in ['D', 'U', 'N', 'E'] {
        node.tap(&mut g, Action::Type(c));
    }
    node.ed(&mut g, Ed::RoundUp);
    node.tap(&mut g, Action::Confirm);
    assert_eq!(g.editor.page, Page::Edit);
    let d = &g.editor.ed.as_ref().unwrap().draft;
    assert_eq!(d.label(), "FROM SEED DUNE R2");
    assert_eq!(d.layout, crate::custom::fork_duel(parse_seed("DUNE"), 1));
}

/// MAKE MAP OF THIS ROUND on a Pixel's 400-column buffer: the round's
/// ground cropped to 320 keeping both guns, the match suspended for RESUME
/// MATCH rather than lost.
#[test]
fn fork_this_round_keeps_both_guns_and_the_match() {
    let (mut g, mut node) = setup(WIDE);
    node.tap(&mut g, Action::Confirm);
    assert_eq!(g.mode, Mode::Versus);
    g.versus.live.as_mut().unwrap().kept = true;
    let live = g.versus.live.as_ref().unwrap().duel.screen.clone();
    assert_eq!(live.width, 400);
    // Pause, then MAKE MAP OF THIS ROUND.
    node.frames(&mut g, 20);
    g.input.touch_active = false;
    node.key(&mut g, Key::Escape);
    assert!(g.versus.live.as_ref().unwrap().paused);
    g.input.touch_active = true;
    node.ed(&mut g, Ed::ForkRound);
    assert_eq!(g.mode, Mode::Editor);
    assert_eq!(g.editor.page, Page::Edit);
    assert!(g.saved_match.is_some(), "the match is suspended, not lost");
    let l = layout(&g);
    assert_eq!(l.width(), LAYOUT_WIDTH);
    assert_eq!(l.guns[0] as usize + l.guns[1] as usize, LAYOUT_WIDTH - 1);
    // Each gun's own side of the ground came with it.
    assert_eq!(
        l.heights[l.guns[0] as usize],
        height_steps(live.field.base[30])
    );
    assert_eq!(
        l.heights[l.guns[1] as usize],
        height_steps(live.field.base[369])
    );
    assert!(!g
        .editor
        .ed
        .as_ref()
        .unwrap()
        .verdict
        .problems
        .iter()
        .any(|(p, _)| matches!(p, Problem::GunNotSeated(_) | Problem::GunOffScreen(_))));
    assert_eq!(g.editor.ed.as_ref().unwrap().draft.label(), "FROM MATCH R1");
    // The menu offers the way back, and takes it: the match as it was.
    node.ed(&mut g, Ed::Menu);
    assert!(g
        .editor_rows()
        .contains(&(RowAct::Leave, "BACK TO MATCH".to_string())));
    node.row(&mut g, RowAct::Leave);
    assert_eq!(g.mode, Mode::Versus);
    assert!(g.saved_match.is_none());
    assert_eq!(g.versus.live.as_ref().unwrap().duel.screen.width, 400);
}

/// A match on a map forks to the map itself, name and all.
#[test]
fn fork_a_round_on_a_map_is_the_map() {
    let (mut g, mut node) = setup(WINDOW);
    node.ed(&mut g, Ed::GroundNext);
    node.tap(&mut g, Action::Confirm);
    assert_eq!(g.mode, Mode::Versus);
    node.frames(&mut g, 20);
    g.input.touch_active = false;
    node.key(&mut g, Key::Escape);
    node.key(&mut g, Key::E);
    assert_eq!(g.mode, Mode::Editor);
    assert_eq!(layout(&g), &crate::custom::bundled::layouts()[0]);
    assert_eq!(g.editor.ed.as_ref().unwrap().draft.label(), "RIDGE");
}

// ----------------------------------------------------------- GROUND row

#[test]
fn the_ground_row_picks_a_map_and_rolling_reads_off() {
    let (mut g, mut node) = setup(WIDE);
    assert!(g.versus.ground.is_none());
    node.ed(&mut g, Ed::GroundNext);
    let pick = g.versus.ground.clone().expect("the first bundled map");
    assert_eq!(pick.layout, crate::custom::bundled::layouts()[0]);
    // Rolling guns cannot be turned on over a map.
    let rolling = g.versus.rolling_off;
    node.tap(&mut g, Action::Up);
    assert_eq!(g.versus.rolling_off, rolling);
    // Back round to GENERATED with `<`.
    node.ed(&mut g, Ed::GroundPrev);
    assert!(g.versus.ground.is_none());
    node.ed(&mut g, Ed::GroundPrev);
    let last = g.grounds().last().unwrap().clone();
    assert_eq!(g.versus.ground.as_ref(), Some(&last));
    // Keys: DOWN steps on.
    g.input.touch_active = false;
    node.key(&mut g, Key::Down);
    assert!(g.versus.ground.is_none());
    node.key(&mut g, Key::Down);
    node.key(&mut g, Key::Enter);
    assert_eq!(g.mode, Mode::Versus);
    let vs = g.versus.live.as_ref().unwrap();
    assert!(vs.kept && vs.layout.is_some());
    assert_eq!(vs.duel.width(), LAYOUT_WIDTH);
    assert_eq!(vs.duel.rules.gun_shift, 0.0, "no rolling on a map");
}

/// A map saved in a slot appears in the GROUND row with its fingerprint,
/// after the bundled ones; one that no longer passes is shown dimmed and
/// does not start.
#[test]
fn saved_maps_join_the_ground_row_and_a_failing_one_does_not_start() {
    let (mut g, mut node) = setup(WINDOW);
    let good = crate::custom::fork_duel(4, 0);
    let mut bad = good.clone();
    for (c, h) in (288 - 19..).zip(&mut bad.heights[288 - 19..288 + 20]) {
        let floor = (276..303).contains(&c);
        *h = height_steps(if floor { 40.0 } else { 108.0 });
    }
    let text = format!(
        "layouts 1\nlayout 2 {}\nlayout 5 {}\n",
        good.to_code().unwrap(),
        bad.to_code().unwrap()
    );
    g.set_layouts(Some(&text));
    let grounds = g.grounds();
    let n = crate::custom::bundled::BUNDLED.len();
    assert_eq!(grounds.len(), n + 2);
    assert_eq!(grounds[n].layout, good);
    assert!(grounds[n].playable);
    assert!(!grounds[n + 1].playable, "shown, not deleted");
    let label = grounds[n].label();
    assert!(
        label.ends_with(&crate::layouts_file::fingerprint(&good)),
        "{label}"
    );
    for _ in 0..n + 2 {
        node.ed(&mut g, Ed::GroundNext);
    }
    assert_eq!(g.versus.ground.as_ref().unwrap().layout, bad);
    node.tap(&mut g, Action::Confirm);
    assert_eq!(g.mode, Mode::VersusSetup);
    assert_eq!(g.status, "THIS MAP DOES NOT PASS - PICK ANOTHER");
}

#[test]
fn the_start_page_and_menu_offer_what_they_should() {
    let (mut g, mut node) = setup(WINDOW);
    node.ed(&mut g, Ed::MakeMap);
    assert_eq!(
        super::editor::test_rows(&g),
        [
            RowAct::Blank,
            RowAct::ForkSeed,
            RowAct::Open,
            RowAct::Paste,
            RowAct::Leave
        ]
    );
    node.row(&mut g, RowAct::Blank);
    node.ed(&mut g, Ed::Menu);
    assert!(
        !super::editor::test_rows(&g).contains(&RowAct::Undo),
        "on screen"
    );
    g.input.touch_active = false;
    assert!(
        super::editor::test_rows(&g).contains(&RowAct::Undo),
        "for keys"
    );
    // A controller reaches every row by focus.
    node.pad(&mut g, Pad::DpadDown);
    assert_eq!(g.editor.focus, 1);
    node.pad(&mut g, Pad::A);
    assert_eq!(g.editor.page, Page::Slots(Purpose::Save), "SAVE");
}

/// The shareware build has no editor and hides MAKE MAP OF THIS ROUND, so
/// its key (pad X, E) on a paused match does nothing: the match stays on
/// screen, and no draft is made or written.
#[test]
fn shareware_make_map_on_a_paused_match_keeps_the_match() {
    let (mut g, mut node) = setup(WINDOW);
    g.tier = crate::tier::Tier::Shareware;
    node.tap(&mut g, Action::Confirm);
    assert_eq!(g.mode, Mode::Versus);
    g.input.touch_active = false;
    node.frames(&mut g, 20);
    node.key(&mut g, Key::Escape);
    assert!(g.versus.live.as_ref().unwrap().paused);
    node.pad(&mut g, Pad::X);
    node.key(&mut g, Key::E);
    assert_eq!(g.mode, Mode::Versus, "the match is still on screen");
    assert!(g.versus.live.is_some());
    assert!(g.saved_match.is_none(), "nor suspended");
    assert!(g.editor.ed.is_none(), "no draft in a build with no editor");
    assert!(node.draft.is_none(), "nor its file");
}

/// A map saved to a slot stays that slot's map through UNDO and REDO of
/// edits made before the save, so SAVE goes on offering its slot rather
/// than a new one, which would keep a second copy of it.
#[test]
fn an_undo_after_a_save_keeps_the_slot_save_offers() {
    let (mut g, mut node) = blank();
    node.drag(
        &mut g,
        (150.0, above_ground(0.0)),
        &[(150.0, above_ground(20.0))],
    );
    node.drag(
        &mut g,
        (60.0, above_ground(0.0)),
        &[(60.0, above_ground(10.0))],
    );
    node.ed(&mut g, Ed::Menu);
    node.row(&mut g, RowAct::Save);
    node.ed(&mut g, Ed::Row(0));
    assert_eq!(g.status, "SAVED TO SLOT 1");
    node.ed(&mut g, Ed::Undo);
    assert_eq!(g.editor.ed.as_ref().unwrap().draft.slot, Some(1));
    node.ed(&mut g, Ed::Redo);
    assert_eq!(g.editor.ed.as_ref().unwrap().draft.slot, Some(1));
    node.ed(&mut g, Ed::Undo);
    node.ed(&mut g, Ed::Menu);
    node.row(&mut g, RowAct::Save);
    let rows = g.slot_rows(Purpose::Save);
    assert_eq!(
        rows[g.editor.list_sel],
        super::editor::SlotRow::Slot(1),
        "SAVE offers the slot the map is saved in: {rows:?}"
    );
}

/// Hunt 2026-12-03, BUG 2. DISCARD MAP keeps the draft's file while its
/// UNDO is offered, and `leave_editor` clears it. PASTE A CODE with a
/// one-gun code leaves the editor another way (`paste` starts the custom
/// challenge straight from `Mode::Editor`), so the file is never cleared:
/// close the game after the challenge and the next launch opens the editor
/// on the map that was discarded.
#[test]
fn a_discarded_map_stays_discarded_when_a_pasted_challenge_leaves_the_editor() {
    let (mut g, mut node) = blank();
    node.drag(
        &mut g,
        (150.0, above_ground(0.0)),
        &[(150.0, above_ground(20.0))],
    );
    assert!(node.draft.is_some(), "the draft is on disk");
    node.ed(&mut g, Ed::Menu);
    node.row(&mut g, RowAct::Discard);
    assert!(g.editor.ed.is_none());
    // A friend's one-gun challenge code, pasted on the start page.
    node.clipboard = salt_line_sim::challenge::layout(salt_line_sim::challenge::ALL[0])
        .to_code()
        .unwrap();
    node.row(&mut g, RowAct::Paste);
    assert_eq!(g.mode, Mode::Playing, "the challenge started");
    assert!(g.play.custom_challenge.is_some());
    // Out of the editor, the discard's UNDO is gone with it; so must the
    // file be, or a launch brings the discarded map back.
    node.frames(&mut g, 30);
    let fx = g.closing(&[]);
    node.apply(&mut g, fx);
    assert_eq!(node.draft, None, "the discarded map is still on disk");
}

/// Deleting the slot that holds the current draft must detach `draft.slot`
/// and mark the draft unsaved again so `draft.txt` is written and leaving
/// the editor does not silently drop the player's map.
#[test]
fn deleting_the_drafts_own_slot_keeps_the_map_as_an_unsaved_draft() {
    let (mut g, mut node) = blank();
    node.drag(
        &mut g,
        (150.0, above_ground(0.0)),
        &[(150.0, above_ground(20.0))],
    );
    let made = layout(&g).clone();
    node.ed(&mut g, Ed::Menu);
    node.row(&mut g, RowAct::Save);
    node.ed(&mut g, Ed::Row(0));
    assert_eq!(g.status, "SAVED TO SLOT 1");
    assert_eq!(g.editor.ed.as_ref().unwrap().draft.slot, Some(1));
    assert!(!g.editor.unsaved());
    assert_eq!(node.draft, None);

    // Go to OPEN A MAP and delete slot 1 while it is still the active draft.
    node.ed(&mut g, Ed::Menu);
    node.row(&mut g, RowAct::NewMap);
    node.row(&mut g, RowAct::Open);
    let rows = g.slot_rows(Purpose::Open);
    let slot_row = rows
        .iter()
        .position(|r| *r == super::editor::SlotRow::Slot(1))
        .unwrap();
    node.ed(&mut g, Ed::Row(slot_row as u8));
    node.ed(&mut g, Ed::Delete);
    assert!(g.layouts.slots.get(1).is_none());
    assert_eq!(
        g.editor.ed.as_ref().unwrap().draft.slot,
        None,
        "deleted slot must no longer be attached to the active draft"
    );
    assert!(
        g.editor.unsaved(),
        "draft is no longer held by any slot and must be unsaved"
    );
    node.frames(&mut g, 1);
    assert!(
        node.draft.is_some(),
        "unsaved draft must be persisted back to disk"
    );
    assert_eq!(
        crate::layouts_file::SavedDraft::parse(node.draft.as_deref().unwrap())
            .unwrap()
            .draft
            .slot,
        None,
        "persisted draft must not reference the deleted slot"
    );

    // Leaving the editor keeps the unsaved draft instead of dropping it.
    node.ed(&mut g, Ed::Back);
    node.row(&mut g, RowAct::Leave);
    assert_eq!(g.mode, Mode::VersusSetup);
    assert!(g.editor.ed.is_some(), "unsaved draft must survive leaving");
    assert_eq!(layout(&g), &made);
    assert!(node.draft.is_some());
}

/// Deleting the slot of an already-modified draft must clear `draft.slot`
/// and rewrite `draft.txt` without the stale slot reference.
#[test]
fn deleting_the_slot_of_a_modified_draft_rewrites_draft_without_stale_slot() {
    let (mut g, mut node) = blank();
    node.drag(
        &mut g,
        (150.0, above_ground(0.0)),
        &[(150.0, above_ground(20.0))],
    );
    node.ed(&mut g, Ed::Menu);
    node.row(&mut g, RowAct::Save);
    node.ed(&mut g, Ed::Row(0));
    assert_eq!(g.editor.ed.as_ref().unwrap().draft.slot, Some(1));

    // Modify the draft so it is already written to disk with `slot 1`.
    node.drag(
        &mut g,
        (80.0, above_ground(0.0)),
        &[(80.0, above_ground(15.0))],
    );
    assert_eq!(
        crate::layouts_file::SavedDraft::parse(node.draft.as_deref().unwrap())
            .unwrap()
            .draft
            .slot,
        Some(1)
    );

    // Delete slot 1 from the slot list.
    node.ed(&mut g, Ed::Menu);
    node.row(&mut g, RowAct::NewMap);
    node.row(&mut g, RowAct::Open);
    let rows = g.slot_rows(Purpose::Open);
    let slot_row = rows
        .iter()
        .position(|r| *r == super::editor::SlotRow::Slot(1))
        .unwrap();
    node.ed(&mut g, Ed::Row(slot_row as u8));
    node.ed(&mut g, Ed::Delete);
    node.frames(&mut g, 1);

    assert_eq!(g.editor.ed.as_ref().unwrap().draft.slot, None);
    assert_eq!(
        crate::layouts_file::SavedDraft::parse(node.draft.as_deref().unwrap())
            .unwrap()
            .draft
            .slot,
        None,
        "draft on disk must be rewritten without the deleted slot"
    );
}

/// Saving a map when preserved lines put `layouts.txt` near `MAX_FILE_CHARS`
/// must refuse the write instead of writing an unreadable file that drops
/// every slot and locks the slot file as damaged.
#[test]
fn saving_past_the_layouts_file_size_limit_refuses_without_damaging_slots() {
    use crate::layouts_file::MAX_FILE_CHARS;

    let (mut g, mut node) = blank();
    node.drag(
        &mut g,
        (150.0, above_ground(0.0)),
        &[(150.0, above_ground(20.0))],
    );
    let small = crate::custom::fork_duel(1, 0);
    let small_code = small.to_code().unwrap();
    let header_and_slot = format!("layouts 1\nlayout 1 {small_code}\n");
    // Leave just enough room that the existing file is valid, while adding a
    // second slot would exceed `MAX_FILE_CHARS`.
    let pad_len = MAX_FILE_CHARS - header_and_slot.len() - 1;
    let initial = format!("{header_and_slot}{}\n", "k".repeat(pad_len));
    assert_eq!(initial.len(), MAX_FILE_CHARS);
    g.set_layouts(Some(&initial));
    node.layouts = Some(initial.clone());
    assert!(!g.layouts.slots.damaged);
    assert_eq!(g.layouts.slots.entries.len(), 1);

    // Attempt to save the current draft into slot 2: must be refused cleanly.
    node.ed(&mut g, Ed::Menu);
    node.row(&mut g, RowAct::Save);
    let rows = g.slot_rows(Purpose::Save);
    let new_row = rows
        .iter()
        .position(|r| *r == super::editor::SlotRow::New(2))
        .unwrap();
    node.ed(&mut g, Ed::Row(new_row as u8));
    assert!(
        !g.layouts.slots.damaged,
        "refused save must not damage the slot file"
    );
    assert_eq!(
        g.layouts.slots.get(1).map(|e| e.code.as_str()),
        Some(small_code.as_str()),
        "existing slot must remain intact"
    );
    assert!(g.layouts.slots.get(2).is_none());
    assert_eq!(
        node.layouts.as_deref(),
        Some(initial.as_str()),
        "on-disk layouts.txt must remain unchanged and within MAX_FILE_CHARS"
    );
    assert!(
        g.editor.unsaved(),
        "draft must remain unsaved when the save is refused"
    );
    node.frames(&mut g, 1);
    assert!(
        node.draft.is_some(),
        "draft must stay persisted on disk after a refused save"
    );

    // Custom challenge save must also respect MAX_FILE_CHARS.
    let challenge = salt_line_sim::challenge::layout(salt_line_sim::challenge::ALL[0]);
    g.play.custom_challenge = Some(challenge);
    g.save_custom_challenge_layout();
    let fx = g.take_effects();
    node.apply(&mut g, fx);
    assert!(!g.layouts.slots.damaged);
    assert_eq!(node.layouts.as_deref(), Some(initial.as_str()));
    assert!(g.layouts.slots.get(2).is_none());
}

/// Undoing a slot overwrite via the toast must restore the draft's previous
/// slot (`None` for a new draft, or its original slot) instead of leaving
/// `draft.slot` pointing at the slot whose overwrite was undone.
#[test]
fn undoing_a_slot_overwrite_restores_the_drafts_previous_slot() {
    let (mut g, mut node) = blank();
    // Save map A into slot 1.
    node.drag(
        &mut g,
        (150.0, above_ground(0.0)),
        &[(150.0, above_ground(20.0))],
    );
    node.ed(&mut g, Ed::Menu);
    node.row(&mut g, RowAct::Save);
    node.ed(&mut g, Ed::Row(0));
    let slot1_before = g.layouts.slots.get(1).unwrap().code.clone();

    // Start a brand-new map B (no slot yet) and save it over slot 1.
    node.ed(&mut g, Ed::Menu);
    node.row(&mut g, RowAct::NewMap);
    node.row(&mut g, RowAct::Blank);
    node.drag(
        &mut g,
        (90.0, above_ground(0.0)),
        &[(90.0, above_ground(22.0))],
    );
    assert_eq!(g.editor.ed.as_ref().unwrap().draft.slot, None);
    node.ed(&mut g, Ed::Menu);
    node.row(&mut g, RowAct::Save);
    let rows = g.slot_rows(Purpose::Save);
    let slot1_row = rows
        .iter()
        .position(|r| *r == super::editor::SlotRow::Slot(1))
        .unwrap();
    node.ed(&mut g, Ed::Row(slot1_row as u8));
    assert_eq!(g.editor.toast.as_ref().unwrap().text, "SLOT 1 REPLACED");
    assert_eq!(g.editor.ed.as_ref().unwrap().draft.slot, Some(1));

    // Undo the overwrite: slot 1 holds map A again, and map B must detach from slot 1.
    node.ed(&mut g, Ed::ToastUndo);
    node.frames(&mut g, 1);
    assert_eq!(g.layouts.slots.get(1).unwrap().code, slot1_before);
    assert_eq!(
        g.editor.ed.as_ref().unwrap().draft.slot,
        None,
        "draft must not stay attached to the slot whose overwrite was undone"
    );
    assert!(g.editor.unsaved());
    assert_eq!(
        crate::layouts_file::SavedDraft::parse(node.draft.as_deref().unwrap())
            .unwrap()
            .draft
            .slot,
        None,
        "persisted draft must not reference the restored slot 1"
    );
    // Opening SAVE again offers a new slot rather than slot 1.
    node.ed(&mut g, Ed::Menu);
    node.row(&mut g, RowAct::Save);
    let rows = g.slot_rows(Purpose::Save);
    assert_eq!(
        rows[g.editor.list_sel],
        super::editor::SlotRow::New(2),
        "SAVE must default to a new slot, not the restored slot 1: {rows:?}"
    );
}

/// If writing the restored slot file fails during a toast UNDO, the draft's
/// saved state must stay aligned with what is still on disk.
#[test]
fn a_failed_toast_undo_does_not_mark_the_saved_draft_unsaved() {
    let (mut g, mut node) = blank();
    node.drag(
        &mut g,
        (150.0, above_ground(0.0)),
        &[(150.0, above_ground(20.0))],
    );
    node.ed(&mut g, Ed::Menu);
    node.row(&mut g, RowAct::Save);
    node.ed(&mut g, Ed::Row(0));

    // Overwrite slot 1 with a new map B.
    node.ed(&mut g, Ed::Menu);
    node.row(&mut g, RowAct::NewMap);
    node.row(&mut g, RowAct::Blank);
    node.drag(
        &mut g,
        (90.0, above_ground(0.0)),
        &[(90.0, above_ground(22.0))],
    );
    node.ed(&mut g, Ed::Menu);
    node.row(&mut g, RowAct::Save);
    let rows = g.slot_rows(Purpose::Save);
    let slot1_row = rows
        .iter()
        .position(|r| *r == super::editor::SlotRow::Slot(1))
        .unwrap();
    node.ed(&mut g, Ed::Row(slot1_row as u8));
    assert_eq!(g.editor.toast.as_ref().unwrap().text, "SLOT 1 REPLACED");
    assert!(!g.editor.unsaved());
    assert_eq!(node.draft, None);

    // Disk fails during UNDO: slot 1 on disk still holds map B.
    node.full = true;
    node.ed(&mut g, Ed::ToastUndo);
    node.frames(&mut g, 2);
    assert_eq!(g.status, "MAPS NOT SAVED");
    assert_eq!(g.editor.ed.as_ref().unwrap().draft.slot, Some(1));
    assert!(
        !g.editor.unsaved(),
        "failed undo must not mark a draft unsaved when its slot still holds it"
    );
    assert_eq!(node.draft, None);
}

/// Undoing a delete of the active draft's own slot must reattach `draft.slot`
/// and restore its saved state once the slot file write succeeds.
#[test]
fn undoing_a_deleted_draft_slot_reattaches_the_slot_and_clears_draft() {
    let (mut g, mut node) = blank();
    node.drag(
        &mut g,
        (150.0, above_ground(0.0)),
        &[(150.0, above_ground(20.0))],
    );
    node.ed(&mut g, Ed::Menu);
    node.row(&mut g, RowAct::Save);
    node.ed(&mut g, Ed::Row(0));
    assert_eq!(g.editor.ed.as_ref().unwrap().draft.slot, Some(1));
    assert!(!g.editor.unsaved());

    node.ed(&mut g, Ed::Menu);
    node.row(&mut g, RowAct::NewMap);
    node.row(&mut g, RowAct::Open);
    let rows = g.slot_rows(Purpose::Open);
    let slot_row = rows
        .iter()
        .position(|r| *r == super::editor::SlotRow::Slot(1))
        .unwrap();
    node.ed(&mut g, Ed::Row(slot_row as u8));
    node.ed(&mut g, Ed::Delete);
    node.frames(&mut g, 1);
    assert_eq!(g.editor.ed.as_ref().unwrap().draft.slot, None);
    assert!(g.editor.unsaved());
    assert!(node.draft.is_some());

    // Undo the delete: slot 1 is back on disk holding the draft's exact map.
    node.ed(&mut g, Ed::ToastUndo);
    node.frames(&mut g, 1);
    assert!(g.layouts.slots.get(1).is_some());
    assert_eq!(g.editor.ed.as_ref().unwrap().draft.slot, Some(1));
    assert!(!g.editor.unsaved());
    assert_eq!(node.draft, None);
}

/// Opposing arrow presses on the same frame must cancel instead of nudging
/// upward, flipping the wind field to `Min`, or ending an active drag stroke.
#[test]
fn opposing_directions_cancel_in_editor_edit() {
    let (mut g, mut node) = blank();
    let col = g.editor.ed.as_ref().unwrap().cursor as usize;
    let base = layout(&g).heights[col];
    let one = height_steps(1.0);

    // Sculpt: equal Up + Down cancels completely.
    node.tick(
        &mut g,
        Intents {
            events: vec![Event::key(Key::Up), Event::key(Key::Down)],
            keys_held: vec![Key::Up, Key::Down],
            ..node.idle()
        },
    );
    node.frames(&mut g, 1);
    assert_eq!(
        layout(&g).heights[col],
        base,
        "equal up and down must cancel"
    );

    // Sculpt: Up (1) + Down (2 via key + D-pad) nudges down once.
    node.tick(
        &mut g,
        Intents {
            events: vec![Event::key(Key::Up), Event::key(Key::Down)],
            keys_held: vec![Key::Up, Key::Down],
            pads: vec![Pad::DpadDown],
            pads_held: vec![Pad::DpadDown],
            ..node.idle()
        },
    );
    node.frames(&mut g, 1);
    assert_eq!(
        layout(&g).heights[col],
        base - one,
        "net down press of 1 must lower ground by one step"
    );

    // Left + Right cancelling while dragging must not end the active stroke.
    node.frames(&mut g, 20);
    node.draw(&mut g);
    node.tick(
        &mut g,
        Intents {
            events: vec![Event::FingerDown {
                index: 0,
                x: 150.0,
                y: above_ground(0.0),
            }],
            ..node.idle()
        },
    );
    assert!(g.editor.ed.as_ref().unwrap().stroking());
    node.tick(
        &mut g,
        Intents {
            events: vec![Event::key(Key::Left), Event::key(Key::Right)],
            keys_held: vec![Key::Left, Key::Right],
            ..node.idle()
        },
    );
    assert!(
        g.editor.ed.as_ref().unwrap().stroking(),
        "canceling left and right must not end an active stroke"
    );
    node.tick(
        &mut g,
        Intents {
            events: vec![Event::FingerUp { index: 0 }],
            ..node.idle()
        },
    );

    // Wind: equal Up + Down must not switch WindField::Max to WindField::Min.
    node.ed(&mut g, Ed::Tool(Tool::Wind));
    g.editor.ed.as_mut().unwrap().wind_field = crate::editor::WindField::Max;
    node.tick(
        &mut g,
        Intents {
            events: vec![Event::key(Key::Up), Event::key(Key::Down)],
            keys_held: vec![Key::Up, Key::Down],
            ..node.idle()
        },
    );
    assert_eq!(
        g.editor.ed.as_ref().unwrap().wind_field,
        crate::editor::WindField::Max,
        "equal up and down on Wind must not flip to Min"
    );
}

/// If a stroke is ended by UNDO or a tool change on the same frame the drag
/// finger lifts (`dropped` is `Some` while `drag` is `None`), that dropped
/// drag must be canceled rather than restarting a new stroke on the frame.
#[test]
fn undo_or_tool_change_on_drag_release_does_not_restart_stroke() {
    // Case 1: Undo on the same frame the sculpting finger lifts.
    let (mut g, mut node) = blank();
    let flat = layout(&g).clone();
    node.frames(&mut g, 20);
    node.draw(&mut g);
    node.tick(
        &mut g,
        Intents {
            events: vec![
                Event::FingerDown {
                    index: 0,
                    x: 100.0,
                    y: above_ground(0.0),
                },
                Event::FingerMoved {
                    index: 0,
                    x: 100.0,
                    y: above_ground(20.0),
                },
            ],
            ..node.idle()
        },
    );
    assert!(g.editor.ed.as_ref().unwrap().stroking());
    assert_eq!(layout(&g).heights[100], height_steps(BLANK_HEIGHT + 20.0));

    // Finger lifts and Undo arrives in the same frame.
    node.tick(
        &mut g,
        Intents {
            events: vec![Event::FingerUp { index: 0 }, Event::key(Key::Z)],
            keys_held: vec![Key::Z],
            ..node.idle()
        },
    );
    assert_eq!(
        layout(&g),
        &flat,
        "undo on the frame a drag lifts must not re-apply the undone stroke"
    );
    assert_eq!(g.input.touch.dropped(), None);
    assert!(!g.editor.ed.as_ref().unwrap().stroking());

    // Case 2: Tool switch to Stamp on the same frame a Sculpt drag lifts must
    // keep the sculpted hill without stamping a Ridge at the drag's release.
    let (mut g, mut node) = blank();
    node.frames(&mut g, 20);
    node.draw(&mut g);
    node.tick(
        &mut g,
        Intents {
            events: vec![
                Event::FingerDown {
                    index: 0,
                    x: 100.0,
                    y: above_ground(0.0),
                },
                Event::FingerMoved {
                    index: 0,
                    x: 100.0,
                    y: above_ground(15.0),
                },
            ],
            ..node.idle()
        },
    );
    let sculpted = layout(&g).clone();
    assert!(g.editor.ed.as_ref().unwrap().stroking());
    let buttons = node.draw(&mut g);
    let stamp = buttons
        .iter()
        .find(|b| b.action == Action::Edit(Ed::Tool(Tool::Stamp)))
        .expect("stamp tool button");
    let (sx, sy) = (
        stamp.rect.x as f32 + stamp.rect.w as f32 / 2.0,
        stamp.rect.y as f32 + stamp.rect.h as f32 / 2.0,
    );
    node.tick(
        &mut g,
        Intents {
            events: vec![
                Event::FingerUp { index: 0 },
                Event::FingerDown {
                    index: 1,
                    x: sx,
                    y: sy,
                },
                Event::FingerUp { index: 1 },
            ],
            ..node.idle()
        },
    );
    assert_eq!(g.editor.ed.as_ref().unwrap().tool, Tool::Stamp);
    assert_eq!(
        layout(&g),
        &sculpted,
        "switching to Stamp on the frame a Sculpt drag lifts must not drop a stamp"
    );
    assert_eq!(g.input.touch.dropped(), None);
}

/// Switching sides in TEST FIRE while a drag aim is active (or released on
/// the same frame) must preserve the previous gun's pre-drag aim and cancel
/// the drag instead of aiming or firing the other gun.
#[test]
fn side_switch_during_drag_cancels_drag_and_restores_aim() {
    let (mut g, mut node) = blank();
    g.save.touch_aim = Some(crate::save_format::TouchAim::Drag);
    node.ed(&mut g, Ed::Test);
    assert_eq!(g.editor.page, Page::Test);

    let left_aim = (600, 500);
    let right_aim = (1100, 750);
    {
        let t = g.editor.test.as_mut().unwrap();
        t.aims = [left_aim, right_aim];
    }
    (g.play.angle_ticks, g.play.power_ticks) = left_aim;

    node.frames(&mut g, 20);
    let buttons = node.draw(&mut g);
    let side_btn = buttons
        .iter()
        .find(|b| b.action == Action::Edit(Ed::TestSide))
        .expect("test side button")
        .rect;

    // Case 1: Start dragging Left gun, then switch sides with a second finger.
    node.tick(
        &mut g,
        Intents {
            events: vec![Event::FingerDown {
                index: 0,
                x: 160.0,
                y: 100.0,
            }],
            ..node.idle()
        },
    );
    node.tick(
        &mut g,
        Intents {
            events: vec![Event::FingerMoved {
                index: 0,
                x: 120.0,
                y: 130.0,
            }],
            ..node.idle()
        },
    );
    assert_ne!(
        (g.play.angle_ticks, g.play.power_ticks),
        left_aim,
        "drag should move Left gun's live aim"
    );

    node.tick(
        &mut g,
        Intents {
            events: vec![
                Event::FingerDown {
                    index: 1,
                    x: side_btn.x as f32 + 2.0,
                    y: side_btn.y as f32 + 2.0,
                },
                Event::FingerUp { index: 1 },
            ],
            ..node.idle()
        },
    );
    let t = g.editor.test.as_ref().unwrap();
    assert_eq!(t.side, crate::versus::Side::Right);
    assert_eq!(
        t.aims[0], left_aim,
        "switching sides mid-drag must save Left gun's pre-drag aim"
    );
    assert_eq!(
        (g.play.angle_ticks, g.play.power_ticks),
        right_aim,
        "canceled drag must not overwrite Right gun's aim"
    );
    assert_eq!(g.input.touch.drag(), None);
    assert_eq!(g.input.drag_from, None);

    // Releasing the original finger must not fire Right gun or alter its aim.
    node.tick(
        &mut g,
        Intents {
            events: vec![Event::FingerUp { index: 0 }],
            ..node.idle()
        },
    );
    assert_eq!(g.editor.test.as_ref().unwrap().shots, 0);
    assert_eq!((g.play.angle_ticks, g.play.power_ticks), right_aim);

    // Case 2: Releasing a drag on the same frame as a side switch must not fire
    // or re-aim the newly selected gun.
    node.frames(&mut g, 20);
    let buttons = node.draw(&mut g);
    let side_btn = buttons
        .iter()
        .find(|b| b.action == Action::Edit(Ed::TestSide))
        .expect("test side button")
        .rect;
    node.tick(
        &mut g,
        Intents {
            events: vec![
                Event::FingerDown {
                    index: 0,
                    x: 160.0,
                    y: 100.0,
                },
                Event::FingerMoved {
                    index: 0,
                    x: 200.0,
                    y: 130.0,
                },
            ],
            ..node.idle()
        },
    );
    assert_ne!((g.play.angle_ticks, g.play.power_ticks), right_aim);
    node.tick(
        &mut g,
        Intents {
            events: vec![
                Event::FingerUp { index: 0 },
                Event::FingerDown {
                    index: 1,
                    x: side_btn.x as f32 + 2.0,
                    y: side_btn.y as f32 + 2.0,
                },
                Event::FingerUp { index: 1 },
            ],
            ..node.idle()
        },
    );
    let t = g.editor.test.as_ref().unwrap();
    assert_eq!(t.side, crate::versus::Side::Left);
    assert_eq!(
        t.shots, 0,
        "releasing a drag on the frame sides switch must not fire the other gun"
    );
    assert_eq!(
        t.aims[1], right_aim,
        "switching sides on drag release must preserve Right gun's pre-drag aim"
    );
    assert_eq!((g.play.angle_ticks, g.play.power_ticks), left_aim);
    assert_eq!(g.input.touch.dropped(), None);
}

/// Leaving TEST FIRE with Back while dragging must clear `drag_from` so a
/// subsequent run or challenge does not revert to TEST FIRE's pre-drag aim,
/// and firing via key/button mid-drag must clear `drag_from` so the aim does
/// not revert after the shot lands.
#[test]
fn leaving_or_firing_test_fire_mid_drag_clears_drag_from() {
    // Case 1: Leaving TEST FIRE via Back mid-drag must not leak drag_from.
    let (mut g, mut node) = blank();
    g.save.touch_aim = Some(crate::save_format::TouchAim::Drag);
    node.ed(&mut g, Ed::Test);
    assert_eq!(g.editor.page, Page::Test);

    let test_aim = (600, 500);
    g.editor.test.as_mut().unwrap().aims[0] = test_aim;
    (g.play.angle_ticks, g.play.power_ticks) = test_aim;

    node.frames(&mut g, 20);
    node.tick(
        &mut g,
        Intents {
            events: vec![
                Event::FingerDown {
                    index: 0,
                    x: 160.0,
                    y: 100.0,
                },
                Event::FingerMoved {
                    index: 0,
                    x: 120.0,
                    y: 130.0,
                },
            ],
            ..node.idle()
        },
    );
    assert_eq!(g.input.drag_from, Some(test_aim));

    node.key(&mut g, Key::Escape);
    assert_eq!(g.editor.page, Page::Edit);
    assert_eq!(g.input.touch.drag(), None);
    assert_eq!(
        g.input.drag_from, None,
        "leaving TEST FIRE mid-drag must clear drag_from"
    );

    // Starting a new run must keep its default aim rather than reverting to test_aim.
    g.start_run(1, false);
    let default_aim = (g.play.angle_ticks, g.play.power_ticks);
    node.tick(&mut g, node.idle());
    assert_eq!(
        (g.play.angle_ticks, g.play.power_ticks),
        default_aim,
        "new run must not inherit stale TEST FIRE drag_from aim"
    );

    // Case 2: Firing with Enter mid-drag must clear drag_from so landing does
    // not revert the gun back to its pre-drag aim.
    let (mut g, mut node) = blank();
    g.save.touch_aim = Some(crate::save_format::TouchAim::Drag);
    node.ed(&mut g, Ed::Test);
    g.editor.test.as_mut().unwrap().aims[0] = test_aim;
    (g.play.angle_ticks, g.play.power_ticks) = test_aim;

    node.frames(&mut g, 20);
    node.tick(
        &mut g,
        Intents {
            events: vec![
                Event::FingerDown {
                    index: 0,
                    x: 160.0,
                    y: 100.0,
                },
                Event::FingerMoved {
                    index: 0,
                    x: 120.0,
                    y: 130.0,
                },
            ],
            ..node.idle()
        },
    );
    let dragged_aim = (g.play.angle_ticks, g.play.power_ticks);
    assert_ne!(dragged_aim, test_aim);

    node.key(&mut g, Key::Enter);
    assert_eq!(g.editor.test.as_ref().unwrap().shots, 1);
    node.tick(&mut g, node.idle());
    assert_eq!(
        g.input.drag_from, None,
        "flight frame after firing mid-drag must clear drag_from"
    );
    for _ in 0..400 {
        node.tick(&mut g, node.idle());
        if g.editor.test.as_ref().unwrap().anim.is_none() {
            break;
        }
    }
    assert_eq!(
        (g.play.angle_ticks, g.play.power_ticks),
        dragged_aim,
        "aim must stay at the fired shot instead of reverting to pre-drag aim"
    );
}
