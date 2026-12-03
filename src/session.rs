use std::{
    ffi::OsString,
    fs, io,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Workspace {
    pub tabs: Vec<Tab>,
    pub active: usize,
    pub zoom: u32,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Tab {
    #[serde(default)]
    pub id: String,
    path: Option<Vec<u16>>,
    pub position: [i32; 2],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub untitled: Option<bool>,
}

impl Tab {
    pub fn new(id: &str, path: Option<&Path>, position: [i32; 2], untitled: Option<bool>) -> Self {
        Self {
            id: id.to_owned(),
            path: path.map(|path| path.as_os_str().encode_wide().collect()),
            position,
            untitled,
        }
    }

    pub fn path(&self) -> Option<PathBuf> {
        self.path
            .as_deref()
            .map(|wide| PathBuf::from(OsString::from_wide(wide)))
    }
}

pub fn new_tab_id() -> String {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!(
        "{}-{stamp}-{}",
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    )
}

pub fn load(directory: Option<&Path>) -> Option<Workspace> {
    let file = directory?.join("session.json");
    let content = fs::read(file).ok()?;
    let mut workspace: Workspace = serde_json::from_slice(&content).ok()?;
    // Assign deterministic IDs to legacy entries: two windows that read the
    // same old session must agree about which blank or untitled tab it was.
    for (index, tab) in workspace.tabs.iter_mut().enumerate() {
        if tab.id.is_empty() {
            tab.id = format!("legacy-{index}");
        }
    }
    Some(workspace)
}

fn find_tab(tabs: &[Tab], requested: &Tab) -> Option<usize> {
    // IDs and identical path spellings are enough for known and offline tabs.
    // Probe the filesystem only when a new window introduced an unknown name.
    tabs.iter()
        .position(|tab| tab.id == requested.id || tab.path.is_some() && tab.path == requested.path)
        .or_else(|| {
            let path = requested.path()?;
            tabs.iter().position(|tab| {
                tab.path()
                    .is_some_and(|candidate| crate::same_file(&candidate, &path))
            })
        })
}

fn merge(base: Option<&Workspace>, local: &Workspace, mut latest: Workspace) -> Workspace {
    let old = base.map_or(&[][..], |w| w.tabs.as_slice());
    let remote_active = latest.tabs.get(latest.active).cloned();
    let local_active = local.tabs.get(local.active);
    let active_changed =
        base.and_then(|w| w.tabs.get(w.active)).map(|t| &t.id) != local_active.map(|t| &t.id);
    // Apply just this window's additions, closures and changed tab state.
    // In particular, closing an unchanged older window cannot resurrect a
    // tab closed elsewhere or erase tabs opened in a newer window.
    latest
        .tabs
        .retain(|tab| find_tab(old, tab).is_none() || find_tab(&local.tabs, tab).is_some());
    for tab in &local.tabs {
        let previous = find_tab(old, tab).map(|index| &old[index]);
        if previous == Some(tab) {
            continue;
        }
        if let Some(index) = find_tab(&latest.tabs, tab) {
            // Keep the shared tab ID when independent windows opened aliases.
            let shared_id = latest.tabs[index].id.clone();
            latest.tabs[index] = tab.clone();
            latest.tabs[index].id = shared_id;
        } else if previous.is_none() {
            latest.tabs.push(tab.clone());
        }
    }
    let preferred = if active_changed {
        local_active
    } else {
        remote_active.as_ref()
    };
    latest.active = preferred
        .and_then(|t| find_tab(&latest.tabs, t))
        .unwrap_or_else(|| latest.active.min(latest.tabs.len().saturating_sub(1)));
    if base.is_none_or(|w| w.zoom != local.zoom) {
        latest.zoom = local.zoom;
    }
    latest
}

pub fn save(
    directory: Option<&Path>,
    base: &mut Option<Workspace>,
    current: Workspace,
) -> io::Result<()> {
    let Some(directory) = directory else {
        return Ok(());
    };
    if base.as_ref() == Some(&current) {
        return Ok(());
    }
    fs::create_dir_all(directory)?;
    // Serialize the entire read/merge/rename, even for simultaneous first launches.
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(directory.join("session.lock"))?;
    lock.lock()?;
    let disk = load(Some(directory));
    let bytes = match disk {
        Some(latest) if Some(&latest) != base.as_ref() => {
            serde_json::to_vec(&merge(base.as_ref(), &current, latest))?
        }
        _ => serde_json::to_vec(&current)?,
    };
    save_file(directory, "session.json", bytes)?;
    *base = Some(current);
    Ok(())
}

pub fn save_file(directory: &Path, name: &str, data: impl AsRef<[u8]>) -> io::Result<()> {
    fs::create_dir_all(directory)?;
    let temp = directory.join(format!("{name}-{}.tmp", std::process::id()));
    let result = fs::write(&temp, data).and_then(|()| fs::rename(&temp, directory.join(name)));
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace(ids: &[&str], active: usize) -> Workspace {
        Workspace {
            tabs: ids
                .iter()
                .map(|id| Tab::new(id, None, [0, 0], Some(false)))
                .collect(),
            active,
            zoom: 100,
        }
    }

    #[test]
    fn concurrent_windows_keep_additions_closures_and_newer_selection() {
        let directory = std::env::temp_dir().join(format!("sketio-session-{}", new_tab_id()));
        let mut first = None;
        save(
            Some(&directory),
            &mut first,
            workspace(&["a", "removed"], 0),
        )
        .unwrap();
        let mut second = load(Some(&directory));
        save(Some(&directory), &mut second, workspace(&["a", "b"], 1)).unwrap();
        let mut older_window = workspace(&["a", "removed", "c"], 0);
        older_window.tabs[0].position = [1, 200];
        save(Some(&directory), &mut first, older_window).unwrap();
        let stored = load(Some(&directory)).unwrap();
        assert_eq!(
            stored
                .tabs
                .iter()
                .map(|t| t.id.as_str())
                .collect::<Vec<_>>(),
            ["a", "b", "c"]
        );
        assert_eq!(stored.tabs[0].position, [1, 200]);
        assert_eq!(stored.tabs[stored.active].id, "b");
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn first_launches_merge_file_aliases_but_keep_distinct_offline_tabs() {
        let directory = std::env::temp_dir().join(format!("sketio-session-{}", new_tab_id()));
        fs::create_dir(&directory).unwrap();
        let file = directory.join("Camel.txt");
        fs::write(&file, "content").unwrap();
        let mut aliases = vec![directory.join("CAMEL.TXT")];
        let link = directory.join("other-name.txt");
        if fs::hard_link(&file, &link).is_ok() {
            aliases.push(link);
        }
        for (index, alias) in aliases.iter().enumerate() {
            let state = directory.join(index.to_string());
            let make = |id, path: &Path, offline: &str| Workspace {
                tabs: vec![
                    Tab::new(id, Some(path), [0, 0], None),
                    Tab::new(offline, Some(&directory.join(offline)), [0, 0], None),
                ],
                active: 0,
                zoom: 100,
            };
            // Both processes loaded an empty profile before either got the write lock.
            save(
                Some(&state),
                &mut None,
                make("first", &file, "missing-a.txt"),
            )
            .unwrap();
            save(
                Some(&state),
                &mut None,
                make("second", alias, "missing-b.txt"),
            )
            .unwrap();
            let workspace = load(Some(&state)).unwrap();
            assert_eq!(workspace.tabs.len(), 3);
            assert_eq!(workspace.tabs[workspace.active].id, "first");
            assert!(workspace.tabs.iter().any(|t| t.id == "missing-a.txt"));
            assert!(workspace.tabs.iter().any(|t| t.id == "missing-b.txt"));
        }
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn simultaneous_first_launches_keep_both_windows_tabs() {
        use std::{sync::Barrier, thread};
        let directory = std::env::temp_dir().join(format!("sketio-session-{}", new_tab_id()));
        let barrier = Barrier::new(2);
        thread::scope(|scope| {
            let (barrier, directory) = (&barrier, &directory);
            for id in ["first", "second"] {
                scope.spawn(move || {
                    barrier.wait();
                    save(Some(directory), &mut None, workspace(&[id], 0)).unwrap();
                });
            }
        });
        let mut tabs = load(Some(&directory)).unwrap().tabs;
        tabs.sort_by(|a, b| a.id.cmp(&b.id));
        assert_eq!(
            tabs.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
            ["first", "second"]
        );
        fs::remove_dir_all(directory).unwrap();
    }
}
