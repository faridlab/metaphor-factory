use std::fmt::Display;

use metaphor_factory::run::Run;

use super::printable;

// Only source literals may contain markup. The same escaping applies to
// element text and double-quoted attributes, including generated links.
pub(super) struct Html {
    prefix: String,
    output: String,
    headings: &'static [&'static str],
}

impl Html {
    pub fn new(prefix: &str) -> Self {
        Self {
            prefix: prefix.to_owned(),
            output: String::new(),
            headings: &[],
        }
    }

    pub fn finish(self) -> String {
        self.output
    }

    pub fn markup(&mut self, literal: &'static str) {
        self.output.push_str(literal);
    }

    pub fn text(&mut self, value: impl Display) {
        self.escape(&printable(&value.to_string()));
    }

    pub fn source(&mut self, text: &str) {
        self.markup("<pre><code>");
        self.escape(&super::multiline(text));
        self.markup("</code></pre>");
    }

    fn escape(&mut self, text: &str) {
        for ch in text.chars() {
            match ch {
                '&' => self.markup("&amp;"),
                '<' => self.markup("&lt;"),
                '>' => self.markup("&gt;"),
                '"' => self.markup("&quot;"),
                '\'' => self.markup("&#39;"),
                other => self.output.push(other),
            }
        }
    }

    pub fn url(&mut self, path: &str) {
        self.text(format!("{}{path}", self.prefix));
    }

    pub fn link(&mut self, href: &str, label: impl Display) {
        self.markup("<a href=\"");
        self.url(href);
        self.markup("\">");
        self.text(label);
        self.markup("</a>");
    }

    pub fn heading(&mut self, title: &str) {
        self.markup("<h2>");
        self.text(title);
        self.markup("</h2>");
    }

    pub fn note(&mut self, message: impl Display) {
        self.markup("<p>");
        self.text(message);
        self.markup("</p>");
    }

    pub fn command(&mut self, command: impl Display) {
        self.markup("<p><code>");
        self.text(command);
        self.markup("</code></p>");
    }

    pub fn table(&mut self, headings: &'static [&'static str]) {
        self.headings = headings;
        self.markup("<table><thead><tr>");
        for heading in headings {
            self.markup("<th scope=\"col\">");
            self.text(heading);
            self.markup("</th>");
        }
        self.markup("</tr></thead><tbody>");
    }

    fn cell(&mut self, index: usize) {
        self.markup("<td data-label=\"");
        self.text(self.headings[index]);
        self.markup("\">");
    }

    pub fn row(&mut self, values: &[&str]) {
        self.markup("<tr>");
        self.cells(0, values);
    }

    pub fn run_row(&mut self, run: &Run, values: &[&str]) {
        self.markup("<tr>");
        self.cell(0);
        self.link(
            &format!("/runs/{}", run.id.get()),
            format_args!("Run {}", run.id.get()),
        );
        self.markup(" <small>");
        self.text(format_args!("{} #{}", run.task.tracker(), run.task.issue()));
        self.markup("</small></td>");
        self.cells(1, values);
    }

    fn cells(&mut self, offset: usize, values: &[&str]) {
        for (index, value) in values.iter().enumerate() {
            self.cell(offset + index);
            self.text(if value.is_empty() { "unknown" } else { *value });
            self.markup("</td>");
        }
        self.markup("</tr>");
    }

    pub fn end_table(&mut self) {
        self.markup("</tbody></table>");
    }
}

#[cfg(test)]
mod tests {
    use super::Html;

    #[test]
    fn text_and_quoted_attributes_share_the_escape_boundary() {
        let hostile = "\"'><img src=x>&\u{202e}\x1b";
        let escaped = "&quot;&#39;&gt;&lt;img src=x&gt;&amp;";
        let mut html = Html::new("/test");
        html.link(hostile, hostile);
        html.command(hostile);
        html.table(&["Value"]);
        html.row(&[hostile]);
        html.end_table();
        let page = html.finish();
        assert!(page.contains(&format!("href=\"/test{escaped}\"")));
        assert_eq!(page.matches(escaped).count(), 4);
        assert!(!page.contains("<img"));
    }
}
