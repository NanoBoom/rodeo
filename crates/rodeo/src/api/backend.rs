use std::path::PathBuf;

use doc::Document;

use super::ctl::CtlClient;
use super::{
    CliContext, CtlReadFormat, CtlReadSnapshot, CtlReadSource, PaneInput, ViewMutation,
    ViewSnapshot,
};
use crate::app::Resume;

pub const DEFAULT_WIDTH: u16 = 120;
pub const DEFAULT_HEIGHT: u16 = 40;
pub const DEFAULT_CELL_W: u32 = 8;
pub const DEFAULT_CELL_H: u32 = 16;

#[derive(Debug, Clone)]
pub enum ViewBackend {
    Ctl(CtlClient),
    File { view_path: PathBuf },
}

impl ViewBackend {
    pub async fn connect(ctx: &CliContext) -> Self {
        match CtlClient::connect(ctx).await {
            Some(client) => Self::Ctl(client),
            None => Self::File {
                view_path: ctx.view_path(),
            },
        }
    }

    pub async fn get_view(&self) -> ViewSnapshot {
        match self {
            Self::Ctl(client) => {
                if let Ok(view) = client.get_view().await {
                    return view;
                }
                default_view_snapshot()
            }
            Self::File { view_path } => {
                let resume = Resume::load(view_path).unwrap_or_default();
                ViewSnapshot {
                    space: resume.space,
                    tabs: resume.tabs,
                    focus: resume.focus,
                    zoomed: resume.zoomed,
                    area_x: 0,
                    area_y: 0,
                    area_width: DEFAULT_WIDTH,
                    area_height: DEFAULT_HEIGHT,
                    cell_width: DEFAULT_CELL_W,
                    cell_height: DEFAULT_CELL_H,
                }
            }
        }
    }

    pub async fn apply_view(&self, mutation: ViewMutation, doc: &Document) -> Result<(), String> {
        let mutation = match mutation {
            ViewMutation::FocusTab { space_id, tab_id } if space_id.is_empty() => {
                let resolved = doc
                    .space_of(&tab_id)
                    .map(|s| s.id.clone())
                    .unwrap_or_default();
                ViewMutation::FocusTab {
                    space_id: resolved,
                    tab_id,
                }
            }
            ViewMutation::FocusPane {
                space_id,
                tab_id,
                pane_id,
            } if space_id.is_empty() || tab_id.is_empty() => {
                let (s, t) = doc.pane(&pane_id).map_or_else(
                    || (space_id, tab_id),
                    |loc| (loc.space.id.clone(), loc.tab.id.clone()),
                );
                ViewMutation::FocusPane {
                    space_id: s,
                    tab_id: t,
                    pane_id,
                }
            }
            other => other,
        };
        match self {
            Self::Ctl(client) => client.apply_view(mutation).await,
            Self::File { view_path } => {
                let mut resume = Resume::load(view_path).unwrap_or_default();
                match mutation {
                    ViewMutation::FocusSpace { space_id } => {
                        resume.space = Some(space_id);
                    }
                    ViewMutation::FocusTab { space_id, tab_id } => {
                        if !space_id.is_empty() {
                            resume.space = Some(space_id.clone());
                            resume.tabs.insert(space_id, tab_id);
                        }
                    }
                    ViewMutation::FocusPane {
                        space_id,
                        tab_id,
                        pane_id,
                    } => {
                        if !space_id.is_empty() && !tab_id.is_empty() {
                            resume.space = Some(space_id.clone());
                            resume.tabs.insert(space_id, tab_id.clone());
                            resume.focus.insert(tab_id, pane_id);
                        }
                    }
                    ViewMutation::SetZoom { tab_id, zoomed } => {
                        if zoomed {
                            if !resume.zoomed.contains(&tab_id) {
                                resume.zoomed.push(tab_id);
                                resume.zoomed.sort();
                            }
                        } else {
                            resume.zoomed.retain(|z| z != &tab_id);
                        }
                    }
                }
                resume.save(view_path).map_err(|e| e.to_string())
            }
        }
    }

    pub async fn read_pane(
        &self,
        pane_id: &str,
        source: CtlReadSource,
        lines: Option<usize>,
        format: CtlReadFormat,
    ) -> Option<CtlReadSnapshot> {
        match self {
            Self::Ctl(client) => client
                .read_pane(pane_id, source, lines, format)
                .await
                .ok()
                .flatten(),
            Self::File { .. } => None,
        }
    }

    pub async fn write_pane(&self, pane_id: &str, input: PaneInput) -> bool {
        match self {
            Self::Ctl(client) => client.write_pane(pane_id, input).await.unwrap_or(false),
            Self::File { .. } => false,
        }
    }
}

pub fn default_view_snapshot() -> ViewSnapshot {
    ViewSnapshot {
        area_width: DEFAULT_WIDTH,
        area_height: DEFAULT_HEIGHT,
        cell_width: DEFAULT_CELL_W,
        cell_height: DEFAULT_CELL_H,
        ..ViewSnapshot::default()
    }
}

#[cfg(test)]
mod tests {
    use doc::{Node, Tab};

    use super::*;

    #[tokio::test]
    async fn file_backend_persists_focus_and_zoom_with_default_geometry() {
        let dir = std::env::temp_dir().join(format!("rodeo-backend-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let view_path = dir.join("default.view.json");
        let backend = ViewBackend::File {
            view_path: view_path.clone(),
        };
        let mut doc = Document::default();
        doc.new_space(
            "sp1",
            "one",
            "/tmp",
            Tab::new("tb1", "1", Node::terminal("p1", "t1")),
        )
        .unwrap();
        backend
            .apply_view(
                ViewMutation::FocusPane {
                    space_id: String::new(),
                    tab_id: String::new(),
                    pane_id: "p1".into(),
                },
                &doc,
            )
            .await
            .unwrap();
        backend
            .apply_view(
                ViewMutation::SetZoom {
                    tab_id: "tb1".into(),
                    zoomed: true,
                },
                &doc,
            )
            .await
            .unwrap();
        let snap = backend.get_view().await;
        assert_eq!(snap.space.as_deref(), Some("sp1"));
        assert_eq!(snap.tabs.get("sp1").map(String::as_str), Some("tb1"));
        assert_eq!(snap.focus.get("tb1").map(String::as_str), Some("p1"));
        assert_eq!(snap.zoomed, vec!["tb1".to_owned()]);
        assert_eq!((snap.area_width, snap.area_height), (120, 40));
        assert_eq!((snap.cell_width, snap.cell_height), (8, 16));
        assert!(
            backend
                .read_pane("p1", CtlReadSource::Visible, None, CtlReadFormat::Text)
                .await
                .is_none()
        );
        assert!(
            !backend
                .write_pane("p1", PaneInput::RawText { text: "hi".into() })
                .await
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
