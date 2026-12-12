use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use pulldown_cmark::Alignment;
use pulldown_cmark_escape::{escape_href, escape_html, escape_html_body_text};

use mermaid_rs_renderer::Theme;

use crate::diagrams::draw_svg_in;
use crate::highlight::highlight_html;
use crate::math::{display_rows, to_unicode};

/// The address of a drawn diagram starts here. No file of a repository has a hidden address, so
/// a diagram never takes the place of one.
pub(super) const DIAGRAM_PREFIX: &str = "/.mdlive/diagram/";

/// A display formula wider than this stays on one row, which the page scrolls sideways.
const DISPLAY_MATH_COLUMNS: usize = 100;

/// The diagrams of the last version of each page shown. Drawing one takes about 9 ms in a release
/// build, so a page shown again reuses each diagram whose source did not change, and forgets the
/// rest.
#[derive(Debug)]
pub(super) struct Diagrams {
    theme: Theme,
    by_page: Mutex<HashMap<PathBuf, Arc<PageDiagrams>>>,
}

#[derive(Debug)]
struct PageDiagrams {
    markdown: String,
    drawn: HashMap<String, Arc<str>>,
}

impl Diagrams {
    pub(super) fn new(theme: Theme) -> Self {
        Self {
            theme,
            by_page: Mutex::default(),
        }
    }

    pub(super) fn svg(&self, name: &str, site: &super::Site) -> Option<Arc<str>> {
        site.find(|path, kind| {
            if kind != super::Kind::Page {
                return None;
            }
            let page = self
                .by_page
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(path)
                .cloned()?;
            let svg = page.drawn.get(name)?;
            let current = std::io::read_to_string(site.open(path).ok()?).ok()?;
            (current == page.markdown).then(|| Arc::clone(svg))
        })
    }

    pub(super) fn redraw<'a>(&'a self, page: &Path, markdown: &'a str) -> Redraw<'a> {
        let earlier = self
            .by_page
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(page)
            .map(|page| page.drawn.clone())
            .unwrap_or_default();
        Redraw {
            diagrams: self,
            page: page.to_path_buf(),
            markdown,
            earlier,
            drawn: HashMap::new(),
        }
    }
}

/// The diagrams of one page as it is shown, kept for its addresses once the page is done.
#[derive(Debug)]
pub(super) struct Redraw<'a> {
    diagrams: &'a Diagrams,
    page: PathBuf,
    markdown: &'a str,
    earlier: HashMap<String, Arc<str>>,
    drawn: HashMap<String, Arc<str>>,
}

impl Redraw<'_> {
    /// The HTML of a Mermaid block, or `None` when the block does not draw.
    pub(super) fn block(&mut self, source: &str) -> Option<String> {
        let mut hasher = DefaultHasher::new();
        source.hash(&mut hasher);
        let name = format!("{:016x}", hasher.finish());
        let svg = match self.earlier.get(&name) {
            Some(svg) => Arc::clone(svg),
            None => draw_svg_in(source, self.diagrams.theme.clone()).ok()?,
        };
        self.drawn.insert(name.clone(), svg);
        let mut html = String::from("<p><img class=\"diagram\" src=\"");
        // A String never refuses a write, so the result carries no error.
        let _ = escape_href(&mut html, &format!("{DIAGRAM_PREFIX}{name}.svg"));
        html.push_str("\" alt=\"Mermaid diagram\"></p>\n");
        Some(html)
    }
}

impl Drop for Redraw<'_> {
    fn drop(&mut self) {
        let drawn = std::mem::take(&mut self.drawn);
        let mut pages = self
            .diagrams
            .by_page
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if drawn.is_empty() {
            pages.remove(&self.page);
        } else {
            pages.insert(
                std::mem::take(&mut self.page),
                Arc::new(PageDiagrams {
                    markdown: self.markdown.to_owned(),
                    drawn,
                }),
            );
        }
    }
}

/// The HTML of a code block in `language`, or `None` when no grammar knows the language.
pub(super) fn code(source: &str, language: &str) -> Option<String> {
    let spans = highlight_html(source, language)?;
    Some(format!("<pre class=\"code\"><code>{spans}</code></pre>\n"))
}

pub(super) fn inline_math(latex: &str) -> String {
    let mut html = String::from("<span class=\"math\">");
    // A String never refuses a write, so the results carry no error.
    let _ = escape_html_body_text(&mut html, &to_unicode(latex));
    html.push_str("</span>");
    html
}

/// A display formula in a block `<span>`, which a paragraph may hold where it may not hold a
/// `<pre>`. The stylesheet keeps its rows, so the columns of a matrix stay aligned.
pub(super) fn display_math(latex: &str) -> String {
    let mut html = String::from("<span class=\"math display\">");
    // A String never refuses a write, so the result carries no error.
    let _ = escape_html(
        &mut html,
        &display_rows(latex, DISPLAY_MATH_COLUMNS).join("\n"),
    );
    html.push_str("</span>");
    html
}

/// The place in a table, so each cell names the side its column aligns to.
#[derive(Debug, Default)]
pub(super) struct Table {
    alignments: Vec<Alignment>,
    in_head: bool,
    column: usize,
}

impl Table {
    pub(super) fn new(alignments: &[Alignment]) -> Self {
        Self {
            alignments: alignments.to_vec(),
            ..Self::default()
        }
    }

    pub(super) fn start_head(&mut self) {
        self.in_head = true;
        self.column = 0;
    }

    pub(super) fn end_head(&mut self) {
        self.in_head = false;
    }

    pub(super) fn start_row(&mut self) {
        self.column = 0;
    }

    pub(super) fn start_cell(&mut self) -> &'static str {
        let alignment = self.alignments.get(self.column).copied();
        self.column += 1;
        match (self.in_head, alignment) {
            (true, Some(Alignment::Left)) => "<th class=\"align-left\">",
            (true, Some(Alignment::Center)) => "<th class=\"align-center\">",
            (true, Some(Alignment::Right)) => "<th class=\"align-right\">",
            (true, _) => "<th>",
            (false, Some(Alignment::Left)) => "<td class=\"align-left\">",
            (false, Some(Alignment::Center)) => "<td class=\"align-center\">",
            (false, Some(Alignment::Right)) => "<td class=\"align-right\">",
            (false, _) => "<td>",
        }
    }

    pub(super) fn end_cell(&self) -> &'static str {
        if self.in_head { "</th>" } else { "</td>" }
    }
}
