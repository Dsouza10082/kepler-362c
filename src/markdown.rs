use eframe::egui::{self, Ui};
use egui_commonmark::{CommonMarkCache, CommonMarkViewer};

fn web_link(target: &str) -> bool {
    url::Url::parse(target)
        .is_ok_and(|url| matches!(url.scheme(), "https" | "http") && url.host_str().is_some())
}

pub fn show(ui: &mut Ui, cache: &mut CommonMarkCache, id: impl std::hash::Hash, text: &str) {
    ui.push_id(("message", id), |ui| {
        // A wide grid must never grow the width used for the following paragraphs.
        let width = ui
            .available_width()
            .min(ui.clip_rect().right() - ui.cursor().left())
            .max(1.);
        ui.set_width(width);
        let style = ui.style_mut();
        style.interaction.selectable_labels = true;
        style.visuals.override_text_color = None;
        style.visuals.widgets.noninteractive.fg_stroke.color = egui::Color32::from_gray(220);
        style.visuals.widgets.active.fg_stroke.color = egui::Color32::from_rgb(255, 190, 124);
        style.visuals.extreme_bg_color = egui::Color32::from_gray(22);
        style
            .text_styles
            .insert(egui::TextStyle::Heading, egui::FontId::proportional(23.));
        style.spacing.button_padding.y = 3.;
        let body = if let Some(upload) = text.strip_prefix(crate::attachment::PREFIX)
            && let Some((path, question)) = upload.split_once('\n')
        {
            let name = path
                .rsplit(std::path::MAIN_SEPARATOR)
                .next()
                .unwrap_or(path);
            ui.label(
                egui::RichText::new(format!("Attached  ·  {name}"))
                    .small()
                    .strong(),
            );
            question
        } else {
            text
        };
        let mut render = |ui: &mut Ui, part: &str, wide: bool| {
            if part.trim().is_empty() {
                return;
            }
            ui.scope(|ui| {
                ui.set_width(width);
                if !wide {
                    ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
                }
                CommonMarkViewer::new()
                    .explicit_image_uri_scheme(true)
                    .show(ui, cache, part);
            });
        };
        // Isolate tables from text flow. Only the table may scroll sideways.
        let mut offset = 0;
        if body.contains('|') {
            use pulldown_cmark::{Event, Options, Parser, Tag};
            for (event, range) in Parser::new_ext(body, Options::ENABLE_TABLES).into_offset_iter() {
                if matches!(event, Event::Start(Tag::Table(_))) {
                    render(ui, &body[offset..range.start], false);
                    egui::ScrollArea::horizontal()
                        .id_salt(("table", range.start))
                        .max_width(width)
                        .auto_shrink([false, true])
                        .show(ui, |ui| render(ui, &body[range.clone()], true));
                    offset = range.end;
                }
            }
        }
        render(ui, &body[offset..], false);
    });
    // The viewer may emit URL commands on click. Never invoke file or application schemes.
    ui.ctx().output_mut(|output| {
        output.commands.retain(|cmd| match cmd {
            egui::OutputCommand::OpenUrl(target) => web_link(&target.url),
            _ => true,
        });
    });
}

#[test]
fn markdown_renders_without_executing_links() {
    assert!(web_link("https://example.com/doc"));
    for target in [
        "file:///tmp/test",
        "javascript:alert(1)",
        "data:text/html,test",
        "custom://run",
    ] {
        assert!(!web_link(target));
    }
    let ctx = egui::Context::default();
    let mut cache = CommonMarkCache::default();
    let output = ctx.run(Default::default(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            show(ui, &mut cache, 0, "# Title\n\n**bold** and *italic*\n\n- first\n- second\n\n```rust\nlet a = 1;\n```\n\n| key | value |\n|---|---|\n| A | B |");
        });
    });
    let text = output
        .shapes
        .into_iter()
        .filter_map(|s| match s.shape {
            egui::epaint::Shape::Text(t) => Some(t.galley.text().to_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        text.contains("Title")
            && text.contains("bold")
            && text.contains("first")
            && !text.contains("**"),
        "{text}"
    );
}

#[test]
fn sentences_wrap_after_wide_tables_and_styled_list_prefixes() {
    let ctx = egui::Context::default();
    let mut cache = CommonMarkCache::default();
    for width in [360., 460.] {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(width, 1700.),
            )),
            ..Default::default()
        };
        let table = concat!(
            "| Name | Details | Status |\n|---|---|---|\n",
            "| A | This column has a very very long description to force the table ",
            "to grow beyond the chat width by a large amount | Pending |\n\n",
            "1. **What specific change** do you want to make to the project? ",
            "(e.g. config edit, dependency updates or documentation)"
        );
        let next = "Here is another sentence that should wrap over multiple lines and never disappear beyond the edge of this narrow window.";
        let output = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        show(ui, &mut cache, 0, table);
                        show(ui, &mut cache, 1, next);
                    });
            });
        });
        let mut checked = 0;
        for shape in output.shapes {
            if let egui::epaint::Shape::Text(t) = shape.shape
                && (t.galley.text().contains("project?")
                    || t.galley.text().contains("another sentence"))
            {
                checked += 1;
                assert!(
                    t.visual_bounding_rect().right() <= width + 1.,
                    "right edge {:?} > {width} in {}",
                    t.visual_bounding_rect(),
                    t.galley.text()
                );
            }
        }
        assert_eq!(checked, 2);
    }
}
