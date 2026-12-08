use std::fmt::Write;

use ratatui::style::Color;

use crate::highlight::code_css;
use crate::theme::Palette;

/// The design of the page, with each colour a variable that `stylesheet` sets from the theme.
const PAGE_STYLE: &str = include_str!("page.css");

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
        // Every theme gives each role an RGB colour.
        if let Color::Rgb(r, g, b) = colour {
            // A String never refuses a write, so the result carries no error.
            let _ = writeln!(css, "  --{name}: #{r:02x}{g:02x}{b:02x};");
        }
    }
    css.push_str("}\n");
    css.push_str(PAGE_STYLE);
    css.push_str(&code_css(palette));
    css
}
