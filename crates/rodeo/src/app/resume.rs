use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Map, Value, json};

use super::App;
use crate::view::View;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Resume {
    pub space: Option<String>,
    pub tabs: HashMap<String, String>,
    pub focus: HashMap<String, String>,
    pub zoomed: Vec<String>,
}

impl Resume {
    pub fn path(prefs: &Path) -> PathBuf {
        prefs.with_extension("view.json")
    }

    pub fn of(view: &View) -> Self {
        let mut zoomed: Vec<String> = view.zoomed.iter().cloned().collect();
        zoomed.sort();
        Self {
            space: view.space.clone(),
            tabs: view.tabs.clone(),
            focus: view.focus.clone(),
            zoomed,
        }
    }

    pub fn load(path: &Path) -> Option<Self> {
        let value: Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
        let map = |key: &str| -> HashMap<String, String> {
            value[key]
                .as_object()
                .into_iter()
                .flatten()
                .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
                .collect()
        };
        Some(Self {
            space: value["space"].as_str().map(str::to_owned),
            tabs: map("tabs"),
            focus: map("focus"),
            zoomed: value["zoomed"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect(),
        })
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let object = |map: &HashMap<String, String>| -> Map<String, Value> {
            map.iter()
                .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                .collect()
        };
        let value = json!({
            "space": self.space,
            "tabs": object(&self.tabs),
            "focus": object(&self.focus),
            "zoomed": self.zoomed,
        });
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let stem = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("view.json");
        let temp = path.with_file_name(format!("{stem}.{pid}.{seq}.tmp"));
        std::fs::write(&temp, serde_json::to_vec_pretty(&value)?)?;
        if let Err(error) = std::fs::rename(&temp, path) {
            let _ = std::fs::remove_file(&temp);
            return Err(error);
        }
        Ok(())
    }

    pub fn apply(self, view: &mut View) {
        if self.space.is_some() {
            view.space = self.space;
        }
        view.tabs.extend(self.tabs);
        view.focus.extend(self.focus);
        view.zoomed.extend(self.zoomed);
    }
}

impl App {
    pub(super) fn resume_view(&mut self) {
        if !self.machines.local().slot.is_ready() {
            return;
        }
        if let Some(resume) = self.resume.take() {
            resume.apply(&mut self.view);
        }
    }

    pub(super) fn save_view(&self) {
        let path = Resume::path(&self.prefs_path);
        if let Err(error) = Resume::of(&self.view).save(&path) {
            tracing::warn!(%error, path = %path.display(), "cannot save the view");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_view_round_trips_through_its_file() {
        let dir = std::env::temp_dir().join(format!("rodeo-resume-{}", std::process::id()));
        let path = Resume::path(&dir.join("default.json"));
        let resume = Resume {
            space: Some("sp1".into()),
            tabs: HashMap::from([("sp1".into(), "tb2".into())]),
            focus: HashMap::from([("tb2".into(), "p3".into())]),
            zoomed: vec!["tb2".into()],
        };
        resume.save(&path).unwrap();
        assert_eq!(path.file_name().unwrap(), "default.view.json");
        assert_eq!(Resume::load(&path), Some(resume.clone()));
        let mut view = View::default();
        resume.apply(&mut view);
        assert_eq!(view.space.as_deref(), Some("sp1"));
        assert!(view.zoomed.contains("tb2"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn concurrent_saves_use_unique_temp_files_and_stay_valid() {
        let dir =
            std::env::temp_dir().join(format!("rodeo-resume-concurrent-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = Resume::path(&dir.join("default.json"));
        std::thread::scope(|scope| {
            for t in 0..8usize {
                let path = path.clone();
                scope.spawn(move || {
                    for i in 0..50usize {
                        let resume = Resume {
                            space: Some(format!("sp-{t}-{i}")),
                            tabs: HashMap::from([(format!("sp-{t}"), format!("tb-{i}"))]),
                            focus: HashMap::from([(format!("tb-{i}"), format!("p-{t}"))]),
                            zoomed: if i % 2 == 0 {
                                vec![format!("tb-{i}")]
                            } else {
                                Vec::new()
                            },
                        };
                        resume.save(&path).expect("concurrent save succeeds");
                        let loaded = Resume::load(&path).expect("saved view is valid json");
                        assert!(loaded.space.is_some());
                    }
                });
            }
        });
        let leftover: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("tmp"))
            .collect();
        assert!(leftover.is_empty(), "leftover tmp files: {leftover:?}");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
