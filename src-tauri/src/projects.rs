//! Which project a session belongs to: the git repository around its folder, with
//! worktrees folded into their main repo and `/mnt/c/...` treated the same as `C:\...`.

use crate::sources::linux_to_unc;
use serde::Serialize;
use std::path::{Path, PathBuf};

#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    /// Grouping key: case-insensitive for Windows paths.
    pub key: String,
    pub name: String,
    /// The project folder, written the way the session's environment writes paths.
    pub path: String,
    /// True when a .git (or worktree) confirmed this root; false means it's just the session folder.
    #[serde(skip)]
    pub confirmed: bool,
}

/// A folder path in either Linux (`/home/x/repo`) or Windows (`C:\Users\x\repo`) syntax.
#[derive(Clone)]
struct PathStr {
    windows: bool,
    parts: Vec<String>, // for Windows the first part is the drive, e.g. "C:"
}

impl PathStr {
    fn parse(p: &str) -> Option<Self> {
        let b = p.as_bytes();
        if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
            let parts = p
                .split(['\\', '/'])
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect();
            return Some(PathStr {
                windows: true,
                parts,
            });
        }
        if p.starts_with('/') {
            let parts: Vec<String> = p
                .split('/')
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect();
            // /mnt/c/Users/... is the Windows folder C:\Users\...
            if parts.len() >= 2
                && parts[0] == "mnt"
                && parts[1].len() == 1
                && parts[1].as_bytes()[0].is_ascii_alphabetic()
            {
                let mut w = vec![format!("{}:", parts[1].to_uppercase())];
                w.extend(parts[2..].iter().cloned());
                return Some(PathStr {
                    windows: true,
                    parts: w,
                });
            }
            return Some(PathStr {
                windows: false,
                parts,
            });
        }
        None
    }

    fn render(&self) -> String {
        if self.windows {
            if self.parts.len() == 1 {
                format!("{}\\", self.parts[0])
            } else {
                self.parts.join("\\")
            }
        } else {
            format!("/{}", self.parts.join("/"))
        }
    }

    fn key(&self) -> String {
        if self.windows {
            self.render().to_lowercase()
        } else {
            self.render()
        }
    }

    /// Where to look for this folder from Windows.
    fn fs_path(&self, distro_root: Option<&Path>) -> Option<PathBuf> {
        if self.windows {
            Some(PathBuf::from(if self.parts.len() == 1 {
                format!("{}\\", self.parts[0])
            } else {
                self.parts.join("\\")
            }))
        } else {
            distro_root.map(|r| linux_to_unc(r, &self.render()))
        }
    }

    /// Home folders (and anything above them) never count as a project root.
    fn is_home_or_above(&self) -> bool {
        let p: Vec<&str> = self.parts.iter().map(String::as_str).collect();
        if self.windows {
            p.len() <= 1 || (p.len() <= 3 && p[1].eq_ignore_ascii_case("Users"))
        } else {
            p.is_empty() || (p[0] == "home" && p.len() <= 2) || (p[0] == "root" && p.len() == 1)
        }
    }
}

/// Cuts `.../repo/.claude/worktrees/<name>/...` (and `.codex`) back to `.../repo`.
fn fold_worktree(p: &mut PathStr) -> bool {
    if let Some(i) = p
        .parts
        .windows(2)
        .position(|w| (w[0] == ".claude" || w[0] == ".codex") && w[1] == "worktrees")
    {
        if i > 0 {
            p.parts.truncate(i);
            return true;
        }
    }
    false
}

/// `.git` as a file means a linked worktree: `gitdir: <repo>/.git/worktrees/<name>`.
fn main_repo_from_gitfile(gitfile: &Path) -> Option<PathStr> {
    let text = std::fs::read_to_string(gitfile).ok()?;
    let dir = text
        .lines()
        .find_map(|l| l.strip_prefix("gitdir:"))?
        .trim()
        .replace('\\', "/");
    let cut = dir.find("/.git/worktrees/")?;
    PathStr::parse(&dir[..cut])
}

/// Finds the project for a session folder. `distro_root` is `\\wsl.localhost\<distro>` for WSL sessions.
pub fn detect(cwd: Option<&str>, distro_root: Option<&Path>) -> Project {
    let Some(mut p) = cwd.and_then(PathStr::parse) else {
        return Project {
            key: "(no folder)".into(),
            name: "(no folder)".into(),
            path: String::new(),
            confirmed: true,
        };
    };
    let original = p.clone();
    let root = if fold_worktree(&mut p) {
        Some(p)
    } else {
        // Walk up to the nearest folder holding .git, stopping at the home folder.
        let mut cur = p;
        let mut found = None;
        for _ in 0..12 {
            if cur.is_home_or_above() {
                break;
            }
            if let Some(dir) = cur.fs_path(distro_root) {
                let git = dir.join(".git");
                if git.is_dir() {
                    found = Some(cur.clone());
                    break;
                }
                if git.is_file() {
                    found = Some(main_repo_from_gitfile(&git).unwrap_or_else(|| cur.clone()));
                    break;
                }
            }
            cur.parts.pop();
        }
        found
    };
    let confirmed = root.is_some();
    let root = root.unwrap_or(original);
    let name = root.parts.last().cloned().unwrap_or_else(|| root.render());
    Project {
        key: root.key(),
        name,
        path: root.render(),
        confirmed,
    }
}

/// A folder with no .git found (deleted, or on a machine we can't look into, such as Claude
/// desktop over SSH) joins the nearest project that contains it, so it isn't a group of its own.
pub fn adopt_orphans<K>(projects: &mut std::collections::HashMap<K, Project>) {
    let parents: Vec<(String, Project)> = projects
        .values()
        .filter(|p| {
            !p.path.is_empty() && !PathStr::parse(&p.path).is_some_and(|s| s.is_home_or_above())
        })
        .map(|p| {
            (
                format!("{}{}", p.key, if p.key.contains('\\') { '\\' } else { '/' }),
                p.clone(),
            )
        })
        .collect();
    for p in projects.values_mut().filter(|p| !p.confirmed) {
        if let Some((_, parent)) = parents
            .iter()
            .filter(|(pre, _)| p.key.starts_with(pre.as_str()))
            .max_by_key(|(pre, _)| pre.len())
        {
            *p = parent.clone();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_folds() {
        let mut p = PathStr::parse("/home/a/work/app/.claude/worktrees/fix-1/src").unwrap();
        assert!(fold_worktree(&mut p));
        assert_eq!(p.render(), "/home/a/work/app");
        let w = PathStr::parse("/mnt/c/Users/A/Docs/x").unwrap();
        assert_eq!(w.render(), "C:\\Users\\A\\Docs\\x");
        assert_eq!(
            w.key(),
            PathStr::parse("c:\\users\\a\\docs\\x").unwrap().key()
        );
        assert!(PathStr::parse("/home/a").unwrap().is_home_or_above());
        assert!(PathStr::parse("C:\\Users\\A").unwrap().is_home_or_above());
        assert!(!PathStr::parse("/home/a/repo").unwrap().is_home_or_above());
    }
}
