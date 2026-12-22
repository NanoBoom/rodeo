use std::fmt;

use serde_json::Value;

use crate::id::Prefix;
use crate::schema::{Axis, Document, Node, Space, Tab};
use crate::tree::Split;

#[derive(Clone, Debug, PartialEq)]
pub enum Error {
    NoSpace(String),
    NoTab(String),
    NoPane(String),
    NoNode(String),
    NotClosable(String),
    IdTaken(String),
    SamePane(String),
    SameTab(String),
    OtherTab(String),
    NoDivider(String, usize),
    Unmeasured(String),
    InvalidRatio(f32),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NoSpace(id) => write!(f, "no space {id:?}"),
            Error::NoTab(id) => write!(f, "no tab {id:?}"),
            Error::NoPane(id) => write!(f, "no pane {id:?}"),
            Error::NoNode(id) => write!(f, "no row or column {id:?}"),
            Error::NotClosable(id) => write!(f, "pane {id:?} cannot be closed"),
            Error::IdTaken(id) => write!(f, "id {id:?} is already in the layout"),
            Error::SamePane(id) => write!(f, "pane {id:?} cannot swap with itself"),
            Error::SameTab(id) => write!(f, "pane is already in tab {id:?}"),
            Error::OtherTab(id) => write!(f, "pane {id:?} is in another tab"),
            Error::NoDivider(id, i) => write!(f, "{id:?} has no divider after child {i}"),
            Error::Unmeasured(id) => write!(f, "no size known for {id:?}"),
            Error::InvalidRatio(r) => write!(f, "split ratio {r} must be within 0.1..=0.9"),
        }
    }
}

impl std::error::Error for Error {}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Moved {
    pub closed_tab: Option<String>,
    pub closed_space: Option<String>,
    pub created_tab: Option<String>,
    pub created_space: Option<String>,
    pub pane_id: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Closed {
    pub panes: Vec<String>,
    pub tabs: Vec<String>,
    pub space: Option<String>,
    pub terminals: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    pub space: String,
    pub tab: Option<String>,
}

impl Place {
    pub fn from_labels(labels: &Value) -> Option<Place> {
        let label = |key: &str| {
            labels
                .get(key)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        Some(Place {
            space: label("herdr.space")?,
            tab: label("herdr.tab"),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Adopted {
    Present {
        pane: String,
    },
    NewSpace {
        space: String,
        tab: String,
        pane: String,
    },
    Split {
        tab: String,
        pane: String,
        container: Option<String>,
    },
    NewTab {
        tab: String,
        pane: String,
    },
}

impl Document {
    pub fn new_space(&mut self, id: &str, name: &str, folder: &str, tab: Tab) -> Result<(), Error> {
        self.free(id)?;
        self.tab_ids_free(&tab)?;
        self.spaces.push(Space {
            id: id.to_owned(),
            name: name.trim().to_owned(),
            folder: folder.to_owned(),
            tabs: vec![trimmed(tab)],
        });
        Ok(())
    }

    pub fn close_space(&mut self, id: &str) -> Result<Closed, Error> {
        let i = self
            .spaces
            .iter()
            .position(|s| s.id == id)
            .ok_or_else(|| Error::NoSpace(id.to_owned()))?;
        let space = self.spaces.remove(i);
        Ok(Closed {
            panes: space
                .tabs
                .iter()
                .flat_map(|t| t.panes().into_iter().map(|p| p.id.clone()))
                .collect(),
            tabs: space.tabs.iter().map(|t| t.id.clone()).collect(),
            terminals: space.addresses(),
            space: Some(space.id),
        })
    }

    pub fn rename_space(&mut self, id: &str, name: &str) -> Result<(), Error> {
        let space = self
            .space_mut(id)
            .ok_or_else(|| Error::NoSpace(id.to_owned()))?;
        name.trim().clone_into(&mut space.name);
        Ok(())
    }

    pub fn new_tab(&mut self, space: &str, tab: Tab, after: Option<&str>) -> Result<(), Error> {
        self.tab_ids_free(&tab)?;
        let target = self
            .space_mut(space)
            .ok_or_else(|| Error::NoSpace(space.to_owned()))?;
        let at = after
            .and_then(|a| target.tab_index(a))
            .map_or(target.tabs.len(), |i| i + 1);
        target.tabs.insert(at, trimmed(tab));
        Ok(())
    }

    pub fn close_tab(&mut self, id: &str) -> Result<Closed, Error> {
        let (si, ti) = self
            .spaces
            .iter()
            .enumerate()
            .find_map(|(si, s)| s.tab_index(id).map(|ti| (si, ti)))
            .ok_or_else(|| Error::NoTab(id.to_owned()))?;
        if self.spaces[si].tabs.len() == 1 {
            let space = self.spaces[si].id.clone();
            return self.close_space(&space);
        }
        let tab = self.spaces[si].tabs.remove(ti);
        Ok(Closed {
            panes: tab.panes().into_iter().map(|p| p.id.clone()).collect(),
            terminals: tab.addresses(),
            tabs: vec![tab.id],
            space: None,
        })
    }

    pub fn rename_tab(&mut self, id: &str, name: &str) -> Result<(), Error> {
        let tab = self
            .tab_mut(id)
            .ok_or_else(|| Error::NoTab(id.to_owned()))?;
        name.trim().clone_into(&mut tab.name);
        Ok(())
    }

    pub fn move_tab(&mut self, id: &str, to: usize) -> Result<(), Error> {
        let space = self
            .spaces
            .iter_mut()
            .find(|s| s.tab(id).is_some())
            .ok_or_else(|| Error::NoTab(id.to_owned()))?;
        let from = space.tab_index(id).expect("the space holds the tab");
        let tab = space.tabs.remove(from);
        let to = to.min(space.tabs.len());
        space.tabs.insert(to, tab);
        Ok(())
    }

    pub fn step_tab(&mut self, id: &str, forward: bool) -> Result<(), Error> {
        let space = self
            .spaces
            .iter()
            .find(|s| s.tab(id).is_some())
            .ok_or_else(|| Error::NoTab(id.to_owned()))?;
        let (from, n) = (
            space.tab_index(id).expect("the space holds the tab"),
            space.tabs.len(),
        );
        let to = match (forward, from) {
            (true, i) if i + 1 >= n => 0,
            (true, i) => i + 1,
            (false, 0) => n - 1,
            (false, i) => i - 1,
        };
        self.move_tab(id, to)
    }

    pub fn move_spaces(&mut self, ids: &[String], before: Option<&str>) -> Result<(), Error> {
        for (i, id) in ids.iter().enumerate() {
            if self.space(id).is_none() || ids[..i].contains(id) {
                return Err(Error::NoSpace(id.clone()));
            }
        }
        if let Some(before) = before
            && (self.space(before).is_none() || ids.iter().any(|id| id == before))
        {
            return Err(Error::NoSpace(before.to_owned()));
        }
        let mut moved: Vec<Space> = ids
            .iter()
            .filter_map(|id| {
                let at = self.spaces.iter().position(|s| &s.id == id)?;
                Some(self.spaces.remove(at))
            })
            .collect();
        let at = before
            .and_then(|b| self.spaces.iter().position(|s| s.id == b))
            .unwrap_or(self.spaces.len());
        let tail = self.spaces.split_off(at);
        self.spaces.append(&mut moved);
        self.spaces.extend(tail);
        Ok(())
    }

    pub fn split_pane(
        &mut self,
        target: &str,
        axis: Axis,
        pane: Node,
    ) -> Result<Option<String>, Error> {
        self.split_pane_with_ratio(target, axis, pane, 0.5)
    }

    pub fn split_pane_with_ratio(
        &mut self,
        target: &str,
        axis: Axis,
        pane: Node,
        ratio: f32,
    ) -> Result<Option<String>, Error> {
        validate_ratio(ratio)?;
        self.pane(target)
            .ok_or_else(|| Error::NoPane(target.to_owned()))?;
        self.free(&pane.id)?;
        let container = self.fresh_id(Prefix::Split);
        let tab = self.tab_of_mut(target).expect("the pane is in a tab");
        Ok(
            match tab
                .root
                .split_with_ratio(target, axis, pane, container, ratio)
            {
                Split::Wrapped(id) => Some(id),
                Split::Inserted | Split::Missing => None,
            },
        )
    }

    pub fn move_pane_to_tab(
        &mut self,
        pane: &str,
        tab: &str,
        target_pane: Option<&str>,
        axis: Axis,
        ratio: Option<f32>,
    ) -> Result<Moved, Error> {
        let ratio = match ratio {
            Some(r) => {
                validate_ratio(r)?;
                r
            }
            None => 0.5,
        };
        let src_tab_id = self
            .pane(pane)
            .ok_or_else(|| Error::NoPane(pane.to_owned()))?
            .tab
            .id
            .clone();
        if src_tab_id == tab {
            return Err(Error::SameTab(tab.to_owned()));
        }
        let dest = self.tab(tab).ok_or_else(|| Error::NoTab(tab.to_owned()))?;
        let anchor = if let Some(tp) = target_pane {
            if tp == pane {
                return Err(Error::SamePane(pane.to_owned()));
            }
            if dest.root.find(tp).is_none_or(|n| !n.is_pane()) {
                return Err(Error::OtherTab(tp.to_owned()));
            }
            Some(tp.to_owned())
        } else {
            dest.panes().last().map(|p| p.id.clone())
        };
        let (mut node, closed_tab, closed_space) = self.extract_pane(pane)?;
        node.size = None;
        if let Some(anchor) = anchor {
            self.split_pane_with_ratio(&anchor, axis, node, ratio)?;
        } else if let Some(children) = self.tab_mut(tab).and_then(|t| t.root.children_mut()) {
            children.push(node);
        } else {
            return Err(Error::NoTab(tab.to_owned()));
        }
        Ok(Moved {
            closed_tab,
            closed_space,
            created_tab: None,
            created_space: None,
            pane_id: pane.to_owned(),
        })
    }

    pub fn move_pane_to_new_tab(
        &mut self,
        pane: &str,
        space: Option<&str>,
        tab_id: &str,
        tab_label: &str,
    ) -> Result<Moved, Error> {
        let located = self
            .pane(pane)
            .ok_or_else(|| Error::NoPane(pane.to_owned()))?;
        let src_space_id = located.space.id.clone();
        let src_tab_id = located.tab.id.clone();
        let src_only_pane = located.tab.panes().len() == 1;
        let dest_space = space.unwrap_or(&src_space_id).to_owned();
        if self.space(&dest_space).is_none() {
            return Err(Error::NoSpace(dest_space));
        }
        if src_only_pane && dest_space == src_space_id {
            return Err(Error::SameTab(src_tab_id));
        }
        self.free(tab_id)?;
        let (mut node, closed_tab, closed_space) = self.extract_pane(pane)?;
        node.size = None;
        self.new_tab(&dest_space, Tab::new(tab_id, tab_label, node), None)?;
        Ok(Moved {
            closed_tab,
            closed_space,
            created_tab: Some(tab_id.to_owned()),
            created_space: None,
            pane_id: pane.to_owned(),
        })
    }

    pub fn move_pane_to_new_workspace(
        &mut self,
        pane: &str,
        space_id: &str,
        space_label: &str,
        folder: &str,
        tab_id: &str,
        tab_label: &str,
    ) -> Result<Moved, Error> {
        self.pane(pane)
            .ok_or_else(|| Error::NoPane(pane.to_owned()))?;
        self.free(space_id)?;
        self.free(tab_id)?;
        let (mut node, closed_tab, closed_space) = self.extract_pane(pane)?;
        node.size = None;
        self.new_space(
            space_id,
            space_label,
            folder,
            Tab::new(tab_id, tab_label, node),
        )?;
        Ok(Moved {
            closed_tab,
            closed_space,
            created_tab: Some(tab_id.to_owned()),
            created_space: Some(space_id.to_owned()),
            pane_id: pane.to_owned(),
        })
    }

    fn extract_pane(
        &mut self,
        pane: &str,
    ) -> Result<(Node, Option<String>, Option<String>), Error> {
        let src_tab_id = self
            .pane(pane)
            .ok_or_else(|| Error::NoPane(pane.to_owned()))?
            .tab
            .id
            .clone();
        let tab = self.tab_of_mut(pane).expect("the pane is in a tab");
        let node = if tab.root.id == pane {
            let dummy = Node::container(src_tab_id.clone(), Axis::Row, Vec::new());
            std::mem::replace(&mut tab.root, dummy)
        } else {
            tab.root.remove(pane).expect("the tab holds the pane")
        };
        let mut closed_tab = None;
        let mut closed_space = None;
        if tab.root.panes().is_empty() {
            let closed = self.close_tab(&src_tab_id)?;
            closed_tab = Some(src_tab_id);
            closed_space = closed.space;
        }
        Ok((node, closed_tab, closed_space))
    }

    pub fn close_pane(&mut self, pane: &str) -> Result<Closed, Error> {
        let found = self
            .pane(pane)
            .ok_or_else(|| Error::NoPane(pane.to_owned()))?;
        if !found.node.closable() {
            return Err(Error::NotClosable(pane.to_owned()));
        }
        self.remove_pane(pane)
    }

    pub fn remove_pane(&mut self, pane: &str) -> Result<Closed, Error> {
        self.pane(pane)
            .ok_or_else(|| Error::NoPane(pane.to_owned()))?;
        let tab = self.tab_of_mut(pane).expect("the pane is in a tab");
        if tab.root.id == pane {
            let id = tab.id.clone();
            return self.close_tab(&id);
        }
        let removed = tab.root.remove(pane).expect("the tab holds the pane");
        let mut closed = Closed {
            panes: vec![pane.to_owned()],
            terminals: removed.addresses(),
            ..Closed::default()
        };
        if tab.root.panes().is_empty() {
            let id = tab.id.clone();
            let rest = self.close_tab(&id)?;
            closed.tabs = rest.tabs;
            closed.space = rest.space;
            closed.panes.extend(rest.panes);
            closed.terminals.extend(rest.terminals);
        }
        Ok(closed)
    }

    pub fn swap_panes(&mut self, a: &str, b: &str) -> Result<(), Error> {
        self.pane(a).ok_or_else(|| Error::NoPane(a.to_owned()))?;
        self.pane(b).ok_or_else(|| Error::NoPane(b.to_owned()))?;
        if a == b {
            return Err(Error::SamePane(a.to_owned()));
        }
        let tab = self.tab_of_mut(a).expect("the pane is in a tab");
        if tab.root.find(b).is_none() {
            return Err(Error::OtherTab(b.to_owned()));
        }
        tab.root.swap(a, b);
        Ok(())
    }

    pub fn set_pane_title(&mut self, pane: &str, title: &str) -> Result<(), Error> {
        self.pane(pane)
            .ok_or_else(|| Error::NoPane(pane.to_owned()))?;
        let tab = self.tab_of_mut(pane).expect("the pane is in a tab");
        let node = tab.root.find_mut(pane).expect("the tab holds the pane");
        let title = title.trim();
        node.title = (!title.is_empty()).then(|| title.to_owned());
        Ok(())
    }

    pub fn adopt(
        &mut self,
        address: &str,
        place: &Place,
        folder: &str,
        shown_tab: Option<&str>,
    ) -> Result<Adopted, Error> {
        if let Some(found) = self.pane_of_terminal(address) {
            return Ok(Adopted::Present {
                pane: found.node.id.clone(),
            });
        }
        let pane = self.fresh_id(Prefix::Pane);
        let block = Node::terminal(pane.clone(), address);
        let labeled = place
            .tab
            .clone()
            .unwrap_or_else(|| self.fresh_id(Prefix::Tab));
        if self.space(&place.space).is_none() {
            let tab = if self.contains_id(&labeled) {
                self.fresh_id(Prefix::Tab)
            } else {
                labeled
            };
            self.new_space(&place.space, "", folder, Tab::new(tab.clone(), "", block))?;
            return Ok(Adopted::NewSpace {
                space: place.space.clone(),
                tab,
                pane,
            });
        }
        if let Some(tab) = self.tab(&labeled) {
            let id = tab.id.clone();
            if let Some(last) = tab.panes().last().map(|p| p.id.clone()) {
                let container = self.split_pane(&last, Axis::Row, block)?;
                return Ok(Adopted::Split {
                    tab: id,
                    pane,
                    container,
                });
            }
            if let Some(children) = self.tab_mut(&id).and_then(|t| t.root.children_mut()) {
                children.push(block);
                return Ok(Adopted::Split {
                    tab: id,
                    pane,
                    container: None,
                });
            }
        }
        let tab = if self.contains_id(&labeled) {
            self.fresh_id(Prefix::Tab)
        } else {
            labeled
        };
        self.new_tab(&place.space, Tab::new(tab.clone(), "", block), shown_tab)?;
        Ok(Adopted::NewTab { tab, pane })
    }

    pub fn remove_gone(&mut self, gone: impl Fn(&str) -> bool) -> Vec<Closed> {
        let doomed: Vec<(String, String)> = self
            .tabs()
            .flat_map(Tab::terminals)
            .filter_map(|n| {
                let address = n.address()?;
                gone(address).then(|| (n.id.clone(), address.to_owned()))
            })
            .collect();
        doomed
            .into_iter()
            .filter_map(|(pane, address)| {
                let holds = self
                    .pane(&pane)
                    .is_some_and(|p| p.node.address() == Some(address.as_str()));
                holds.then(|| self.remove_pane(&pane).ok()).flatten()
            })
            .collect()
    }

    fn free(&self, id: &str) -> Result<(), Error> {
        if self.contains_id(id) {
            Err(Error::IdTaken(id.to_owned()))
        } else {
            Ok(())
        }
    }

    fn tab_ids_free(&self, tab: &Tab) -> Result<(), Error> {
        self.free(&tab.id)?;
        tab.root.walk().try_for_each(|n| self.free(&n.id))
    }
}

fn trimmed(mut tab: Tab) -> Tab {
    tab.name = tab.name.trim().to_owned();
    tab
}

fn validate_ratio(ratio: f32) -> Result<(), Error> {
    if !ratio.is_finite() || !(0.1..=0.9).contains(&ratio) {
        return Err(Error::InvalidRatio(ratio));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::Size;

    fn sample_doc() -> Document {
        let mut doc = Document::default();
        doc.new_space(
            "sp1",
            "one",
            "/tmp/a",
            Tab::new("tb1", "t1", Node::terminal("p1", "t1")),
        )
        .unwrap();
        doc
    }

    #[test]
    fn split_pane_with_ratio_validates_and_sets_weights() {
        let mut doc = sample_doc();
        for bad in [0.0, 0.05, 0.95, 1.0, f32::NAN, f32::INFINITY] {
            assert!(matches!(
                doc.split_pane_with_ratio("p1", Axis::Row, Node::terminal("p2", "t2"), bad),
                Err(Error::InvalidRatio(_))
            ));
        }
        doc.split_pane_with_ratio("p1", Axis::Row, Node::terminal("p2", "t2"), 0.3)
            .unwrap();
        let children = doc.tab("tb1").unwrap().root.children();
        let Some(Size::Weight { weight: w1 }) = children[0].size else {
            panic!("expected weight on p1");
        };
        let Some(Size::Weight { weight: w2 }) = children[1].size else {
            panic!("expected weight on p2");
        };
        assert!((w1 - 0.3).abs() < 1e-5, "w1={w1}");
        assert!((w2 - 0.7).abs() < 1e-5, "w2={w2}");

        // Cross-axis wrap preserves ratio weights.
        doc.split_pane_with_ratio("p2", Axis::Column, Node::terminal("p3", "t3"), 0.25)
            .unwrap();
        let col = doc.tab("tb1").unwrap().root.children()[1].children();
        let Some(Size::Weight { weight: c1 }) = col[0].size else {
            panic!("expected weight on p2 inside wrap");
        };
        let Some(Size::Weight { weight: c2 }) = col[1].size else {
            panic!("expected weight on p3 inside wrap");
        };
        assert!((c1 - 0.25).abs() < 1e-5, "c1={c1}");
        assert!((c2 - 0.75).abs() < 1e-5, "c2={c2}");
    }

    #[test]
    fn move_pane_to_tab_collapses_empty_source_space() {
        let mut doc = sample_doc();
        doc.new_space(
            "sp2",
            "two",
            "/tmp/b",
            Tab::new("tb2", "t2", Node::terminal("p2", "t2")),
        )
        .unwrap();
        assert_eq!(
            doc.move_pane_to_tab("p1", "tb1", None, Axis::Row, None),
            Err(Error::SameTab("tb1".into()))
        );
        let moved = doc
            .move_pane_to_tab("p1", "tb2", Some("p2"), Axis::Column, Some(0.4))
            .unwrap();
        assert_eq!(moved.closed_tab.as_deref(), Some("tb1"));
        assert_eq!(moved.closed_space.as_deref(), Some("sp1"));
        assert_eq!(moved.pane_id, "p1");
        assert!(doc.space("sp1").is_none());
        let located = doc.pane("p1").unwrap();
        assert_eq!(located.space.id, "sp2");
        assert_eq!(located.tab.id, "tb2");
        assert_eq!(located.node.address(), Some("t1"));
    }

    #[test]
    fn move_pane_to_new_tab_and_new_workspace() {
        let mut doc = sample_doc();
        // Lone pane moving to new tab in same space is SameTab.
        assert_eq!(
            doc.move_pane_to_new_tab("p1", None, "tb2", "new"),
            Err(Error::SameTab("tb1".into()))
        );
        doc.split_pane("p1", Axis::Row, Node::terminal("p2", "t2"))
            .unwrap();
        let moved = doc
            .move_pane_to_new_tab("p2", Some("sp1"), "tb2", "second")
            .unwrap();
        assert_eq!(moved.closed_tab, None);
        assert_eq!(moved.created_tab.as_deref(), Some("tb2"));
        assert_eq!(doc.pane("p2").unwrap().tab.id, "tb2");

        let moved_ws = doc
            .move_pane_to_new_workspace("p2", "sp2", "ws2", "/tmp/w2", "tb3", "main")
            .unwrap();
        assert_eq!(moved_ws.closed_tab.as_deref(), Some("tb2"));
        assert_eq!(moved_ws.closed_space, None);
        assert_eq!(moved_ws.created_space.as_deref(), Some("sp2"));
        assert_eq!(moved_ws.created_tab.as_deref(), Some("tb3"));
        assert_eq!(doc.pane("p2").unwrap().space.id, "sp2");
        assert_eq!(doc.pane("p2").unwrap().node.address(), Some("t2"));
    }
}
