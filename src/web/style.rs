use std::fmt::Write;

use mermaid_rs_renderer::Theme;
use ratatui::style::Color;

use crate::highlight::code_css;
use crate::theme::Palette;

/// The design of the page, with each colour a variable that `stylesheet` sets from the theme.
const PAGE_STYLE: &str = include_str!("page.css");

/// The Agave font of the headings and the code, by the address `page.css` gives each style.
/// fonts/OFL.txt holds its licence, which lets a program carry the font.
const FONTS: [(&str, &[u8]); 2] = [
    (
        "/.mdlive/agave-regular.ttf",
        include_bytes!("fonts/Agave-Regular.ttf"),
    ),
    (
        "/.mdlive/agave-bold.ttf",
        include_bytes!("fonts/Agave-Bold.ttf"),
    ),
];

/// The font at a request path, when the path names one.
pub(super) fn font(path: &str) -> Option<&'static [u8]> {
    FONTS
        .iter()
        .find(|(address, _)| *address == path)
        .map(|(_, font)| *font)
}

/// The whole stylesheet of the page: the theme colours, the design, and the code colours.
pub(super) fn stylesheet(palette: &Palette) -> String {
    let colours = [
        ("base", palette.base),
        ("surface", palette.surface),
        ("overlay", palette.overlay),
        ("muted", palette.muted),
        ("subtle", palette.subtle),
        ("text", palette.text),
        ("love", palette.love),
        ("gold", palette.gold),
        ("rose", palette.rose),
        ("pine", palette.pine),
        ("foam", palette.foam),
        ("iris", palette.iris),
        ("leaf", palette.leaf),
        ("highlight-med", palette.highlight_med),
        ("highlight-high", palette.highlight_high),
    ];
    let mut css = String::from(":root {\n");
    for (name, colour) in colours {
        // A String never refuses a write, so the result carries no error.
        let _ = writeln!(css, "  --{name}: {};", hex(colour));
    }
    css.push_str("}\n");
    css.push_str(PAGE_STYLE);
    css.push_str(&code_css(palette));
    css
}

/// The Mermaid theme of the page: boxes on the surface colour, lines and text in the theme.
pub(super) fn diagram_theme(palette: &Palette) -> Theme {
    let surface = hex(palette.surface);
    let overlay = hex(palette.overlay);
    let text = hex(palette.text);
    let border = hex(palette.highlight_high);
    let line = hex(palette.subtle);
    Theme {
        primary_color: surface.clone(),
        primary_text_color: text.clone(),
        primary_border_color: border.clone(),
        line_color: line.clone(),
        secondary_color: overlay.clone(),
        tertiary_color: overlay.clone(),
        edge_label_background: hex(palette.base),
        cluster_background: overlay.clone(),
        cluster_border: border.clone(),
        background: String::from("transparent"),
        sequence_actor_fill: surface.clone(),
        sequence_actor_border: border.clone(),
        sequence_actor_line: line,
        sequence_note_fill: overlay.clone(),
        sequence_note_border: border.clone(),
        sequence_activation_fill: overlay,
        sequence_activation_border: border,
        text_color: text,
        ..Theme::dark()
    }
}

/// A colour as CSS writes it. Every theme gives each role an RGB colour, so any other kind of
/// colour falls back to the text colour of the page.
fn hex(colour: Color) -> String {
    match colour {
        Color::Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
        _ => String::from("currentColor"),
    }
}
