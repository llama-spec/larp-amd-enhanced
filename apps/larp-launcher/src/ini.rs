//! Comment-preserving INI parser/writer for `settings.ini` (matching
//! `larp-hle::settings::file`) and `launcher.ini`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use larp_game::settings::{Page, SETTINGS};

fn parse_entry(line: &str) -> Option<(&str, &str)> {
    let t = line.trim();
    if t.is_empty() || t.starts_with([';', '#', '[']) {
        return None;
    }
    let (key, value) = t.split_once('=')?;
    let value = value.split([';', '#']).next().unwrap_or("");
    Some((key.trim(), value.trim()))
}

fn section_name(page: Page) -> &'static str {
    match page {
        Page::Picture => "picture",
        Page::ReShade => "reshade",
        Page::Overlay => "overlay",
        Page::Untested => "untested",
    }
}

/// Comment-preserving `settings.ini` document.
#[derive(Clone, Debug)]
pub struct IniDoc {
    lines: Vec<String>,
}

impl IniDoc {
    pub fn parse(text: &str) -> Self {
        Self {
            lines: text
                .trim_start_matches('\u{FEFF}')
                .lines()
                .map(str::to_owned)
                .collect(),
        }
    }

    pub fn blank_settings() -> Self {
        let mut lines = vec![
            "; Compatibility layer settings — managed by larp-launcher and the in-game F10 menu."
                .to_owned(),
            "; `default` leaves the title's own value unchanged.".to_owned(),
            String::new(),
            "[picture]".to_owned(),
        ];
        for s in SETTINGS.iter().filter(|s| s.page == Page::Picture) {
            lines.push(format!("{} = default", s.key));
        }
        lines.push(String::new());
        lines.push("[reshade]".to_owned());
        for s in SETTINGS.iter().filter(|s| s.page == Page::ReShade) {
            lines.push(format!("{} = default", s.key));
        }
        lines.push(String::new());
        lines.push("[overlay]".to_owned());
        for s in SETTINGS.iter().filter(|s| s.page == Page::Overlay) {
            lines.push(format!("{} = default", s.key));
        }
        lines.push(String::new());
        lines.push("[untested]".to_owned());
        for s in SETTINGS.iter().filter(|s| s.page == Page::Untested) {
            lines.push(format!("{} = default", s.key));
        }
        Self { lines }
    }

    pub fn load_or_blank(path: &Path) -> Self {
        match std::fs::read_to_string(path) {
            Ok(text) if !text.trim().is_empty() => Self::parse(&text),
            _ => Self::blank_settings(),
        }
    }

    pub fn entries(&self) -> BTreeMap<String, String> {
        let mut map = BTreeMap::new();
        for l in &self.lines {
            if let Some((k, v)) = parse_entry(l) {
                map.insert(k.to_owned(), v.to_owned());
            }
        }
        map
    }

    pub fn set(&mut self, key: &str, value: &str, section: &str) {
        let line = format!("{key} = {value}");
        if let Some(i) = self
            .lines
            .iter()
            .rposition(|l| parse_entry(l).is_some_and(|(k, _)| k == key))
        {
            self.lines[i] = line;
            return;
        }
        let header = format!("[{section}]");
        match self.lines.iter().position(|l| l.trim() == header) {
            Some(start) => {
                let end = self.lines[start + 1..]
                    .iter()
                    .position(|l| l.trim().starts_with('['))
                    .map_or(self.lines.len(), |n| start + 1 + n);
                let after = (start + 1..end)
                    .rev()
                    .find(|&i| parse_entry(&self.lines[i]).is_some())
                    .unwrap_or(start);
                self.lines.insert(after + 1, line);
            }
            None => {
                if !self.lines.is_empty() && !self.lines.last().unwrap().is_empty() {
                    self.lines.push(String::new());
                }
                self.lines.push(header);
                self.lines.push(line);
            }
        }
    }

    pub fn set_setting(&mut self, key: &str, value: &str, page: Page) {
        self.set(key, value, section_name(page));
    }

    pub fn to_text(&self) -> String {
        let mut out = self.lines.join("\n");
        out.push('\n');
        out
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, self.to_text())
    }
}

/// Finds an existing `settings.ini` inside `data_dir` (e.g. `<data_dir>/<title_id>/settings.ini`
/// or `<data_dir>/settings.ini`).
pub fn find_settings_ini(data_dir: &Path) -> Option<PathBuf> {
    let direct = data_dir.join("settings.ini");
    if direct.is_file() {
        return Some(direct);
    }
    let read = std::fs::read_dir(data_dir).ok()?;
    let mut candidates: Vec<PathBuf> = read
        .flatten()
        .map(|e| e.path().join("settings.ini"))
        .filter(|p| p.is_file())
        .collect();
    candidates.sort();
    candidates.into_iter().next()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_comments_and_updates_in_place() {
        let mut doc = IniDoc::parse(
            "; header comment\n[picture]\n; upscaler comment\nupscaler = default\n[untested]\nlod_scale = default\n",
        );
        doc.set_setting("upscaler", "fsr", Page::Picture);
        doc.set_setting("lod_scale", "2", Page::Untested);
        let text = doc.to_text();
        assert!(text.contains("; header comment"));
        assert!(text.contains("; upscaler comment"));
        assert!(text.contains("upscaler = fsr"));
        assert!(text.contains("lod_scale = 2"));
        let map = doc.entries();
        assert_eq!(map.get("upscaler").map(String::as_str), Some("fsr"));
        assert_eq!(map.get("lod_scale").map(String::as_str), Some("2"));
    }
}
