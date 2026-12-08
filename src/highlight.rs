use std::str::FromStr;
use std::sync::LazyLock;

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;
use syntect::easy::HighlightLines;
use syntect::highlighting::{
    self as syntect_style, FontStyle, ScopeSelectors, StyleModifier, Theme, ThemeItem,
    ThemeSettings,
};
use syntect::html::{ClassStyle, ClassedHTMLGenerator, css_for_theme_with_class_style};
use syntect::parsing::SyntaxSet;
use syntect::util::LinesWithEndings;

use crate::theme::Palette;

/// bat's grammars, which add TypeScript, TOML and others to syntect's own set. Loading them takes
/// about 100 ms in a release build, so it happens once for the life of the process, not per reload.
static SYNTAXES: LazyLock<SyntaxSet> = LazyLock::new(two_face::syntax::extra_newlines);

/// Rose Pine's own mapping of token kinds to colours.
fn tokens(palette: &Palette) -> [(&'static str, Color, FontStyle); 10] {
    [
        (
            "comment, punctuation.definition.comment",
            palette.muted,
            FontStyle::ITALIC,
        ),
        (
            "string, constant.character, punctuation.definition.string",
            palette.gold,
            FontStyle::empty(),
        ),
        (
            "constant.numeric, constant.language",
            palette.gold,
            FontStyle::empty(),
        ),
        (
            "keyword, storage, keyword.operator.word",
            palette.pine,
            FontStyle::empty(),
        ),
        (
            "keyword.operator, punctuation",
            palette.subtle,
            FontStyle::empty(),
        ),
        (
            "entity.name.function, support.function, meta.function-call",
            palette.rose,
            FontStyle::empty(),
        ),
        (
            "entity.name.type, entity.name.class, support.type, support.class",
            palette.foam,
            FontStyle::empty(),
        ),
        ("entity.name.tag", palette.foam, FontStyle::empty()),
        (
            "entity.other.attribute-name",
            palette.iris,
            FontStyle::empty(),
        ),
        (
            "variable.language, support.constant",
            palette.love,
            FontStyle::empty(),
        ),
    ]
}

/// One styled line per source line, or `None` when no grammar knows `language`.
pub fn highlight(code: &str, language: &str, palette: &Palette) -> Option<Vec<Vec<Span<'static>>>> {
    if language.is_empty() {
        return None;
    }
    let syntax = SYNTAXES.find_syntax_by_token(language)?;
    let theme = code_theme(palette);
    let mut highlighter = HighlightLines::new(syntax, &theme);
    let mut lines = Vec::new();
    for line in LinesWithEndings::from(code) {
        let ranges = highlighter.highlight_line(line, &SYNTAXES).ok()?;
        let spans = ranges
            .into_iter()
            .map(|(style, text)| {
                Span::styled(text.trim_end_matches('\n').to_string(), convert(style))
            })
            .filter(|span| !span.content.is_empty())
            .collect();
        lines.push(spans);
    }
    Some(lines)
}

/// Each class of a token in a web page starts with this, so no class of the page itself clashes.
const CLASS_STYLE: ClassStyle = ClassStyle::SpacedPrefixed { prefix: "c-" };

/// The code as HTML spans whose classes name its tokens, or `None` when no grammar knows
/// `language`. The colours live in `code_css`, so the page needs no style attribute.
pub fn highlight_html(code: &str, language: &str) -> Option<String> {
    if language.is_empty() {
        return None;
    }
    let syntax = SYNTAXES.find_syntax_by_token(language)?;
    let mut html = ClassedHTMLGenerator::new_with_class_style(syntax, &SYNTAXES, CLASS_STYLE);
    for line in LinesWithEndings::from(code) {
        html.parse_html_for_line_which_includes_newline(line).ok()?;
    }
    Some(html.finalize())
}

/// The stylesheet that colours `highlight_html` with the same token colours as the terminal.
pub fn code_css(palette: &Palette) -> String {
    // The theme is built in this module from a palette, and only a malformed theme fails here.
    css_for_theme_with_class_style(&code_theme(palette), CLASS_STYLE).unwrap_or_default()
}

fn convert(style: syntect_style::Style) -> Style {
    let mut converted = Style::new().fg(Color::Rgb(
        style.foreground.r,
        style.foreground.g,
        style.foreground.b,
    ));
    if style.font_style.contains(FontStyle::ITALIC) {
        converted = converted.add_modifier(Modifier::ITALIC);
    }
    if style.font_style.contains(FontStyle::BOLD) {
        converted = converted.add_modifier(Modifier::BOLD);
    }
    converted
}

fn syntect_color(color: Color) -> syntect_style::Color {
    match color {
        Color::Rgb(r, g, b) => syntect_style::Color { r, g, b, a: 0xff },
        _ => syntect_style::Color::WHITE,
    }
}

fn code_theme(palette: &Palette) -> Theme {
    let scopes = tokens(palette)
        .into_iter()
        .filter_map(|(selector, color, font_style)| {
            Some(ThemeItem {
                scope: ScopeSelectors::from_str(selector).ok()?,
                style: StyleModifier {
                    foreground: Some(syntect_color(color)),
                    background: None,
                    font_style: Some(font_style),
                },
            })
        })
        .collect();
    Theme {
        name: Some(palette.name.to_string()),
        author: None,
        settings: ThemeSettings {
            foreground: Some(syntect_color(palette.text)),
            ..ThemeSettings::default()
        },
        scopes,
    }
}
