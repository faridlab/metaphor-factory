use std::collections::BTreeMap;

use super::{Diagram, Html, Node};

impl Node {
    fn label(&self) -> String {
        if self.state.is_empty() {
            self.id.clone()
        } else {
            format!("{} · {}", self.state, self.id)
        }
    }

    pub(super) fn description(&self) -> String {
        let mut parts = vec![self.kind.clone()];
        if let Some(name) = &self.name {
            parts.push(name.clone());
        }
        for (label, value) in [
            ("baseline", &self.baseline),
            ("when", &self.when),
            ("gate", &self.gate),
            ("agent", &self.agent),
        ] {
            if let Some(value) = value {
                parts.push(format!("{label} {value}"));
            }
        }
        parts.join(" · ")
    }

    fn attributes(&self, h: &mut Html) {
        h.markup(" data-step=\"");
        h.text(&self.id);
        h.markup("\" data-kind=\"");
        h.text(&self.kind);
        h.markup("\" data-after=\"");
        h.text(self.after.join(" "));
        h.markup("\" data-state=\"");
        h.text(self.state);
        h.markup("\">");
    }

    fn list_item(&self, h: &mut Html) {
        h.markup("<li");
        self.attributes(h);
        h.markup("<b>");
        h.text(self.label());
        h.markup("</b> · ");
        h.text(self.description());
        if !self.after.is_empty() {
            h.note(format_args!("After {}", self.after.join(", ")));
        }
        for note in &self.notes {
            h.note(note);
        }
        h.markup("</li>");
    }

    fn height(&self) -> usize {
        68 + self.notes.len() * 22
    }

    fn draw(&self, h: &mut Html, y: usize) {
        h.markup("<g");
        self.attributes(h);
        h.markup("<rect x=\"90\" width=\"540\" rx=\"9\" y=\"");
        h.text(y);
        h.markup("\" height=\"");
        h.text(self.height());
        h.markup("\"/>");
        line(h, y + 27, &self.label());
        line(h, y + 50, &self.description());
        for (i, note) in self.notes.iter().enumerate() {
            line(h, y + 72 + i * 22, note);
        }
        h.markup("</g>");
    }
}

fn line(h: &mut Html, y: usize, text: &str) {
    h.markup("<text x=\"106\" y=\"");
    h.text(y);
    h.markup("\">");
    if text.chars().count() > 58 {
        h.markup("<title>");
        h.text(text);
        h.markup("</title>");
        h.text(text.chars().take(55).collect::<String>());
        h.markup("…");
    } else {
        h.text(text);
    }
    h.markup("</text>");
}

impl Diagram {
    pub(super) fn draw(&self, h: &mut Html) {
        let mut labels = self.notes.clone();
        for (key, value) in &self.limits {
            if let Some(n) = value {
                labels.push(format!("{key} · {n}"));
            }
        }
        let mut y = labels.len() * 22 + 12;
        let mut positions = BTreeMap::new();
        for node in &self.steps {
            positions.insert(&node.id, (y, y + node.height()));
            y += node.height() + 30;
        }
        h.markup("<div class=\"workflow\"><svg aria-hidden=\"true\" viewBox=\"0 0 640 ");
        h.text(y);
        h.markup("\"><defs><marker id=\"arrow\" viewBox=\"0 0 10 10\" refX=\"9\" refY=\"5\" markerWidth=\"6\" markerHeight=\"6\" orient=\"auto\"><path d=\"M0 0L10 5L0 10Z\"/></marker></defs>");
        for (i, label) in labels.iter().enumerate() {
            line(h, i * 22 + 18, label);
        }
        for (i, node) in self.steps.iter().enumerate() {
            let (top, _) = positions[&node.id];
            let previous = node.previous.as_ref().unwrap_or(&node.after);
            let removed = previous.iter().filter(|id| !node.after.contains(id));
            for parent in node.after.iter().chain(removed) {
                if let Some(&(_, bottom)) = positions.get(parent) {
                    h.markup("<path class=\"edge");
                    if !previous.contains(parent) {
                        h.markup(" added");
                    } else if !node.after.contains(parent) {
                        h.markup(" removed");
                    }
                    h.markup("\" d=\"");
                    if bottom + 30 == top {
                        h.text(format_args!("M360 {bottom} V{top}"));
                    } else {
                        let lane = 12 + (i % 7) * 10;
                        h.text(format_args!(
                            "M90 {} H{lane} V{} H90",
                            bottom - 20,
                            top + 20
                        ));
                    }
                    h.markup("\"/>");
                }
            }
            node.draw(h, top);
        }
        h.markup("</svg><div>");
        for label in labels {
            h.note(label);
        }
        h.markup("<ol aria-label=\"Workflow steps\">");
        for node in &self.steps {
            node.list_item(h);
        }
        h.markup("</ol></div></div>");
    }
}
