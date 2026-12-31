//! Review a saved log independently of the machine selected in the workspace.
use super::*;
use std::io::Read;

const BYTE_LIMIT: u64 = 4 << 20;
const LINE_LIMIT: usize = 100_000;
const PRESETS: &[&str] = &["timed out", "timeout", "reset", "failed to load", "probe failed"];

#[derive(Default)]
pub(super) struct Review {
    name: String,
    lines: Vec<String>,
    query: String,
    // Line index and byte offset of the first match. Never scan large log lines during repaint.
    hits: Vec<(usize, usize)>,
    current: usize,
    error: String,
}

impl Review {
    fn open(&mut self, path: &Path) -> Result<()> {
        let info = path.metadata()?;
        ensure!(info.is_file(), "Choose a regular text file.");
        ensure!(info.len() <= BYTE_LIMIT, "Choose a log no larger than 4 MiB.");
        let mut bytes = Vec::new();
        fs::File::open(path)?.take(BYTE_LIMIT + 1).read_to_end(&mut bytes)?;
        ensure!(bytes.len() as u64 <= BYTE_LIMIT, "Choose a log no larger than 4 MiB.");
        let text = std::str::from_utf8(&bytes).context("Choose a UTF-8 text log.")?;
        ensure!(!text.contains('\0'), "Choose a UTF-8 text log.");
        let text = text.trim_start_matches('\u{feff}');
        ensure!(text.lines().count() <= LINE_LIMIT, "Choose a log with at most 100,000 lines.");
        self.lines = text.lines().map(str::to_owned).collect();
        self.name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        self.search();
        Ok(())
    }

    fn search(&mut self) {
        self.current = 0;
        self.hits.clear();
        if !self.query.is_empty() {
            let term = self.query.to_ascii_lowercase();
            for (index, line) in self.lines.iter().enumerate() {
                if let Some(at) = line.to_ascii_lowercase().find(&term) {
                    self.hits.push((index, at));
                }
            }
        }
    }

    pub(super) fn show(&mut self, ui: &mut Ui) {
        ui.heading("Review Log");
        ui.horizontal_wrapped(|ui| {
            if ui.button("Open Log…").clicked()
                && let Some(path) = FileDialog::new().pick_file()
            {
                self.error = self
                    .open(&path)
                    .err()
                    .map(|e| format!("Could not open {}. {e:#}", path.display()))
                    .unwrap_or_default();
            }
            if !self.name.is_empty() {
                ui.label(format!("{}  ·  {} lines", self.name, self.lines.len()));
                if ui.button("Close Log").clicked() {
                    *self = Self::default();
                }
            }
        });
        if !self.error.is_empty() {
            ui.colored_label(ui.visuals().error_fg_color, &self.error);
        }
        if self.name.is_empty() {
            ui.label("Open a saved driver or system log. Use UTF-8 text up to 4 MiB and 100,000 lines.");
            return;
        }
        if self.lines.is_empty() {
            ui.label("The file is empty.");
            return;
        }
        ui.separator();
        let mut changed = false;
        ui.horizontal_wrapped(|ui| {
            ui.label("When a line contains");
            changed =
                ui.add(TextEdit::singleline(&mut self.query).hint_text("Text to match").char_limit(128)).changed();
            ui.label("show the surrounding lines.");
        });
        ui.horizontal_wrapped(|ui| {
            ui.label("Driver messages");
            for &term in PRESETS {
                if ui.selectable_label(self.query == term, term).clicked() {
                    self.query = term.into();
                    changed = true;
                }
            }
        });
        if changed {
            self.search();
        }
        ui.colored_label(DIM, "Matches literal text. Capitalization is ignored for A–Z.");
        if self.query.is_empty() {
            return;
        }
        let count = self.hits.len();
        if count == 0 {
            ui.label("No matching lines.");
            return;
        }
        ui.horizontal_wrapped(|ui| {
            if ui.add_enabled(self.current > 0, Button::new("Previous")).clicked() {
                self.current -= 1;
            }
            if ui.add_enabled(self.current + 1 < count, Button::new("Next")).clicked() {
                self.current += 1;
            }
            ui.label(format!("Match {} of {count}", self.current + 1));
        });
        ui.separator();
        let (hit, at) = self.hits[self.current];
        for index in hit.saturating_sub(3)..(hit + 4).min(self.lines.len()) {
            let line = &self.lines[index];
            let text = if index == hit { excerpt(line, at, self.query.len()) } else { excerpt(line, 0, 0) };
            let row = RichText::new(format!("{:>6}  {text}", index + 1)).monospace();
            ui.add(Label::new(if index == hit { row.color(MINT) } else { row }).wrap().selectable(true));
        }
    }
}

/// Keep the match visible even when the log puts a long payload before it.
fn excerpt(line: &str, at: usize, length: usize) -> String {
    let start = line.floor_char_boundary(at.saturating_sub(96));
    let end = line.ceil_char_boundary((at + length + 320).min(line.len()));
    let left = if start == 0 { "" } else { "…" };
    let right = if end == line.len() { "" } else { "…" };
    format!("{left}{}{right}", &line[start..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_search_matches_literal_text_and_resets_navigation() -> Result<()> {
        let path = std::env::temp_dir().join(Uuid::new_v4().to_string());
        fs::write(&path, "\u{feff}PCI [0].*\r\nreset\nRESET reset\nPCI 0")?;
        let mut review = Review { query: "reset".into(), ..Default::default() };
        review.open(&path)?;
        assert_eq!(review.lines[0], "PCI [0].*");
        assert_eq!(review.hits, [(1, 0), (2, 0)]);
        review.current = 1;
        review.query = "[0].*".into();
        review.search();
        assert_eq!(review.current, 0);
        assert_eq!(review.hits, [(0, 4)]);
        review.query.clear();
        review.search();
        assert!(review.hits.is_empty());
        fs::remove_file(path)?;
        Ok(())
    }

    #[test]
    fn invalid_logs_leave_the_previous_log_available() -> Result<()> {
        let path = std::env::temp_dir().join(Uuid::new_v4().to_string());
        fs::write(&path, "Timeout")?;
        let mut review = Review { query: "timeout".into(), ..Default::default() };
        review.open(&path)?;
        for invalid in [vec![255], vec![0], vec![b'\n'; LINE_LIMIT + 1], vec![b'x'; BYTE_LIMIT as usize + 1]] {
            fs::write(&path, invalid)?;
            assert!(review.open(&path).is_err());
            assert_eq!(review.hits, [(0, 0)]);
            assert_eq!(review.lines, ["Timeout"]);
        }
        fs::remove_file(path)?;
        Ok(())
    }

    #[test]
    fn driver_preset_navigates_matching_lines_and_close_clears_the_log() {
        let ctx = Context::default();
        theme(&ctx);
        let mut review = Review {
            name: "driver.log".into(),
            lines: vec!["Bus reset".into(), "Ready".into(), "RESET".into()],
            ..Default::default()
        };
        let mut frame = |events| {
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(480., 460.))),
                events,
                ..Default::default()
            };
            ctx.run(input, |ctx| {
                CentralPanel::default().show(ctx, |ui| review.show(ui));
            })
        };
        let mut click = |label: &str| {
            let output = frame(vec![]);
            let pos = output
                .shapes
                .iter()
                .find_map(|s| match &s.shape {
                    Shape::Text(t) if t.galley.text() == label => Some(t.pos + t.galley.size() / 2.),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("Missing {label}"));
            frame(vec![Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                frame(vec![Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                }]);
            }
        };
        click("reset");
        click("Next");
        click("Match 2 of 2");
        click("Previous");
        click("Match 1 of 2");
        click("Close Log");
        assert!(review.lines.is_empty() && review.query.is_empty() && review.hits.is_empty());
    }

    #[test]
    fn long_multibyte_lines_keep_the_match_in_view() {
        let long = format!("{}RESET{}", "界".repeat(2000), "ë".repeat(2000));
        let shown = excerpt(&long, long.find("RESET").unwrap(), 5);
        assert!(shown.len() < 450 && shown.starts_with('…') && shown.ends_with('…') && shown.contains("RESET"));
    }
}
