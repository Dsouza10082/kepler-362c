//! The native mascot stays alive when its conversation window is closed.
use crate::mascot::{Mascot, Mood};
use eframe::egui::*;
use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSScreen, NSWindowCollectionBehavior as Behavior};
use objc2_foundation::{NSUserDefaults, ns_string};
use std::time::Duration;

const SIZE: Vec2 = vec2(94., 104.);
const PANEL: Vec2 = vec2(500., 660.);
const TITLE: &str = "Kepler-362c";

fn work_area(point: Option<Pos2>) -> Option<Rect> {
    let displays = NSScreen::screens(MainThreadMarker::new()?);
    let primary = displays.firstObject()?;
    // AppKit measures upward from the primary display's bottom, egui downward from its top.
    let top = primary.frame().size.height;
    let bounds = |display: &NSScreen| {
        let f = display.visibleFrame();
        Rect::from_min_size(
            pos2(f.origin.x as f32, (top - f.origin.y - f.size.height) as f32),
            vec2(f.size.width as f32, f.size.height as f32),
        )
    };
    if let Some(p) = point {
        for display in displays.iter() {
            let rect = bounds(&display);
            if rect.expand(10.).contains(p) {
                return Some(rect);
            }
        }
    }
    Some(bounds(&primary))
}

fn home(area: Rect) -> Pos2 {
    area.right_bottom() - SIZE - vec2(16., 14.)
}

pub fn viewport() -> ViewportBuilder {
    let mut view = ViewportBuilder::default()
        .with_title(TITLE)
        .with_inner_size(SIZE)
        .with_resizable(false)
        .with_active(false)
        .with_transparent(true)
        .with_has_shadow(false)
        .with_decorations(false)
        .with_always_on_top();
    if let Some(area) = work_area(None) {
        view = view.with_position(saved_position().unwrap_or_else(|| home(area)))
    }
    view
}

fn panel_rect(area: Rect, anchor: Rect) -> Rect {
    let area = area.shrink(8.);
    let size = PANEL.min(area.size());
    let left = anchor.left() - size.x - 8.;
    let right = anchor.right() + 8.;
    let x = if left >= area.left() { left } else { right };
    let position = pos2(x, anchor.bottom() - size.y)
        .max(area.min)
        .min(area.max - size);
    Rect::from_min_size(position, size)
}

fn panel_at(ctx: &Context) -> ViewportBuilder {
    let anchor = ctx.input(|i| i.viewport().outer_rect);
    let mut view = ViewportBuilder::default()
        .with_title("Kepler-362c · Talk")
        .with_inner_size(PANEL)
        .with_min_inner_size([410., 480.])
        .with_decorations(false);
    if let Some(area) = work_area(anchor.map(|r| r.center())) {
        let rect = panel_rect(
            area,
            anchor.unwrap_or_else(|| Rect::from_min_size(home(area), SIZE)),
        );
        view = view.with_position(rect.min).with_inner_size(rect.size());
    }
    view
}

// Keep window geometry in macOS preferences so it is available before storage opens.
fn saved_position() -> Option<Pos2> {
    let prefs = NSUserDefaults::standardUserDefaults();
    if !prefs.boolForKey(ns_string!("MascotPositionSaved")) {
        return None;
    }
    let p = pos2(
        prefs.doubleForKey(ns_string!("MascotX")) as f32,
        prefs.doubleForKey(ns_string!("MascotY")) as f32,
    );
    if !p.is_finite() {
        return None;
    }
    let screens = NSScreen::screens(MainThreadMarker::new()?);
    let top = screens.firstObject()?.frame().size.height;
    for screen in screens.iter() {
        let frame = screen.frame();
        let bounds = Rect::from_min_size(
            pos2(
                frame.origin.x as f32,
                (top - frame.origin.y - frame.size.height) as f32,
            ),
            vec2(frame.size.width as f32, frame.size.height as f32),
        );
        if bounds.contains(p + SIZE / 2.) {
            return Some(fit_position(p, bounds));
        }
    }
    None
}

fn fit_position(p: Pos2, bounds: Rect) -> Pos2 {
    p.min(bounds.max - SIZE).max(bounds.min)
}

fn save_position(p: Pos2) {
    let prefs = NSUserDefaults::standardUserDefaults();
    prefs.setDouble_forKey(p.x as f64, ns_string!("MascotX"));
    prefs.setDouble_forKey(p.y as f64, ns_string!("MascotY"));
    prefs.setBool_forKey(true, ns_string!("MascotPositionSaved"));
}

/// The status while a command waits for a click.
pub const QUESTION: &str = "Question";

#[derive(Default)]
pub struct Companion {
    last: Option<Pos2>,
    panel: Option<ViewportBuilder>,
    pub focus: bool,
    configured: bool,
}

impl Companion {
    pub fn reset(&mut self, ctx: &Context) {
        if let Some(area) = work_area(None) {
            let p = home(area);
            save_position(p);
            self.last = Some(p);
            ctx.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::OuterPosition(p));
        }
    }

    pub fn panel(&self) -> Option<ViewportBuilder> {
        self.panel.clone()
    }
    pub fn collapse(&mut self, ctx: &Context) {
        self.panel = None;
        self.focus = false;
        ctx.request_repaint_of(ViewportId::ROOT);
    }

    fn open(&mut self, ctx: &Context) {
        if let Some(marker) = MainThreadMarker::new() {
            let app = NSApplication::sharedApplication(marker);
            app.unhide(None);
            app.activate();
        }
        self.panel.get_or_insert_with(|| panel_at(ctx));
        self.focus = true;
        ctx.request_repaint();
    }

    /// Draw the mascot with a word about its state. Returns true when it asks for Settings.
    pub fn draw(
        &mut self,
        ctx: &Context,
        mascot: &Mascot,
        reduced: bool,
        status: Option<&str>,
    ) -> bool {
        if !self.configured
            && let Some(marker) = MainThreadMarker::new()
        {
            let app = NSApplication::sharedApplication(marker);
            for w in app.windows().iter() {
                if w.title().to_string() == TITLE {
                    w.setCollectionBehavior(
                        Behavior::CanJoinAllSpaces | Behavior::FullScreenAuxiliary,
                    );
                    self.configured = true;
                    break;
                }
            }
        }
        if let Some(p) = ctx.input(|i| i.viewport().outer_rect.map(|r| r.min))
            && p.is_finite()
            && self.last != Some(p)
        {
            save_position(p);
            self.last = Some(p);
        }
        // A macOS window drag can finish without a pointer event inside the window.
        ctx.request_repaint_after(Duration::from_millis(750));
        let mut settings = false;
        CentralPanel::default().frame(Frame::NONE).show(ctx, |ui| {
            let rect = ui.max_rect();
            let response = ui
                .interact(rect, ui.id().with("mascot"), Sense::click_and_drag())
                .on_hover_cursor(CursorIcon::PointingHand);
            let sprite =
                Rect::from_center_size(rect.center_top() + vec2(0., 41.), Vec2::splat(82.));
            mascot.paint(ui, sprite, reduced);
            let text = status.unwrap_or(mascot.mood.label());
            let color = match mascot.mood {
                Mood::Idle if status.is_some() => Color32::LIGHT_GRAY,
                Mood::Idle | Mood::Done => Color32::from_rgb(90, 227, 155),
                Mood::Analysis => Color32::from_rgb(63, 219, 255),
                Mood::Working => Color32::from_rgb(255, 144, 61),
                Mood::Finding => Color32::from_rgb(255, 99, 194),
                Mood::Alert => Color32::from_rgb(255, 215, 73),
                Mood::Intrusion => Color32::from_rgb(255, 92, 90),
            };
            let painter = ui.painter();
            let galley =
                painter.layout_no_wrap(text.into(), FontId::proportional(12.), Color32::WHITE);
            let pill = Rect::from_center_size(
                rect.center_bottom() - vec2(0., 12.),
                vec2(galley.size().x + 26., 21.),
            );
            painter.rect_filled(pill, 11, Color32::from_black_alpha(225));
            painter.circle_filled(pill.left_center() + vec2(10., 0.), 3., color);
            painter.galley(
                pill.center() - galley.size() / 2. + vec2(5., 0.),
                galley,
                Color32::WHITE,
            );
            if response.secondary_clicked() {
                self.open(ctx);
                settings = true;
            } else if response.drag_started() {
                ctx.send_viewport_cmd(ViewportCommand::StartDrag);
            } else if response.clicked() {
                // The panel with the question can be behind another window.
                if self.panel.is_some() && status != Some(QUESTION) {
                    self.collapse(ctx)
                } else {
                    self.open(ctx)
                }
            }
        });
        settings
    }
}

#[test]
fn places_panel_on_screen() {
    for x in [0., -1440., 1440.] {
        let screen = Rect::from_min_size(pos2(x, 30.), vec2(1440., 780.));
        for anchor in [home(screen), screen.min, screen.center()] {
            let icon = Rect::from_min_size(anchor, SIZE);
            let panel = panel_rect(screen, icon);
            assert!(screen.contains_rect(panel));
            assert!(!icon.intersects(panel));
        }
    }
}

#[test]
fn restores_and_clamps_positions_on_secondary_displays() {
    let area = Rect::from_min_size(pos2(-1920., 0.), vec2(1920., 1080.));
    assert_eq!(fit_position(pos2(-560., 40.), area), pos2(-560., 40.));
    assert_eq!(fit_position(pos2(-50., 1040.), area), area.max - SIZE);
    assert_eq!(fit_position(pos2(-1930., -50.), area), area.min);
}
