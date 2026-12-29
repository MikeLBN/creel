//! `Creel.ini` next to the program: plain `name=value` lines.

use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Default)]
pub struct Settings {
    map: BTreeMap<String, String>,
    dirty: bool,
}

fn file() -> PathBuf {
    std::env::current_exe().unwrap_or_default().with_file_name("Creel.ini")
}

impl Settings {
    pub fn load() -> Settings {
        let text = std::fs::read_to_string(file()).unwrap_or_default();
        let map = text
            .lines()
            .filter_map(|l| l.split_once('='))
            .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
            .collect();
        Settings { map, dirty: false }
    }

    pub fn save(&mut self) {
        if !std::mem::take(&mut self.dirty) {
            return;
        }
        let text: String = self.map.iter().map(|(k, v)| format!("{k}={v}\r\n")).collect();
        let f = file();
        let tmp = f.with_extension("ini.tmp");
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, &f);
        }
    }

    pub fn get(&self, k: &str) -> Option<&str> {
        self.map.get(k).map(String::as_str)
    }
    pub fn text(&self, k: &str, default: &str) -> String {
        self.get(k).unwrap_or(default).to_string()
    }
    pub fn num(&self, k: &str, default: i64) -> i64 {
        self.get(k).and_then(|v| v.parse().ok()).unwrap_or(default)
    }
    pub fn on(&self, k: &str, default: bool) -> bool {
        self.get(k).map_or(default, |v| v == "1")
    }
    pub fn set(&mut self, k: &str, v: impl ToString) {
        let v = v.to_string();
        if self.map.get(k) != Some(&v) {
            self.map.insert(k.into(), v);
            self.dirty = true;
        }
    }
    pub fn set_on(&mut self, k: &str, v: bool) {
        self.set(k, i32::from(v));
    }
}
