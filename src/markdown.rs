use eframe::egui::{self, Ui};
use egui_commonmark::{CommonMarkCache, CommonMarkViewer};

fn web_link(target: &str) -> bool {
    url::Url::parse(target)
        .is_ok_and(|url| matches!(url.scheme(), "https" | "http") && url.host_str().is_some())
}

pub fn show(ui: &mut Ui, cache: &mut CommonMarkCache, id: usize, text: &str) {
    ui.push_id(("message", id), |ui| {
        let width = ui.available_width().max(1.) as usize;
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
            && let Some((name, question)) = upload.split_once('\n')
        {
            ui.label(
                egui::RichText::new(format!("Attached  ·  {name}"))
                    .small()
                    .strong(),
            );
            question
        } else {
            text
        };
        CommonMarkViewer::new()
            .explicit_image_uri_scheme(true)
            .max_image_width(Some(width))
            .default_width(Some(width))
            .show(ui, cache, body);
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
