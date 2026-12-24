//! Parsed cards kept between loads, for a reader that loads the same files again and again (the
//! TUI's display refresh). A file is read again only when its metadata changed. Everything that
//! edits a card loads it from disk (`Tracker::load`).

use crate::card::Card;
use crate::store::{self, Project, Tracker};
use anyhow::Result;
use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// What tells one version of a file from another: a rename brings a new inode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Stamp {
    dev: u64,
    ino: u64,
    mtime: (i64, i64),
    ctime: (i64, i64),
    len: u64,
}

impl Stamp {
    pub(crate) fn of(m: &fs::Metadata) -> Stamp {
        Stamp { dev: m.dev(), ino: m.ino(), mtime: (m.mtime(), m.mtime_nsec()), ctime: (m.ctime(), m.ctime_nsec()), len: m.len() }
    }
}

type Files = HashMap<PathBuf, (Stamp, Card)>;

#[derive(Default)]
pub struct CardCache {
    /// tasks dir → its cards
    tasks: HashMap<PathBuf, Files>,
    /// the PROJECT.md files
    projects: Files,
    reads: u64,
}

impl CardCache {
    /// How many files were read from disk so far.
    pub fn reads(&self) -> u64 {
        self.reads
    }
}

/// One walk over a set of files: what it saw replaces the old entries, so deleted files drop out.
struct Pass<'a> {
    old: Files,
    new: Files,
    reads: &'a mut u64,
}

impl<'a> Pass<'a> {
    fn new(files: &mut Files, reads: &'a mut u64) -> Pass<'a> {
        Pass { old: std::mem::take(files), new: Files::new(), reads }
    }

    fn read(&mut self, path: PathBuf) -> Result<Card> {
        // before reading: a write in between makes the next pass read again
        let stamp = Stamp::of(&fs::metadata(&path)?);
        if let Some((was, card)) = self.old.remove(&path) {
            if was == stamp {
                self.new.insert(path, (was, card.clone()));
                return Ok(card);
            }
        }
        *self.reads += 1;
        // a file that cannot be read or parsed is not kept
        let card = Card::parse(path.clone(), &fs::read_to_string(&path)?)?;
        self.new.insert(path, (stamp, card.clone()));
        Ok(card)
    }

    /// `complete`: the walk saw every file; else what it did not reach is kept.
    fn finish(mut self, complete: bool) -> Files {
        if !complete {
            self.new.extend(self.old);
        }
        self.new
    }
}

/// `list_all_projects`, reading only the changed PROJECT.md files. Keeps the cards of active
/// projects and of `keep` (the selected one, which may be archived); forgets the rest.
pub fn list_projects_cached(cache: &mut CardCache, keep: Option<&str>) -> Result<Vec<Project>> {
    list_projects_cached_in(&store::home(), cache, keep)
}

fn list_projects_cached_in(home: &Path, cache: &mut CardCache, keep: Option<&str>) -> Result<Vec<Project>> {
    let mut pass = Pass::new(&mut cache.projects, &mut cache.reads);
    let all = store::list_all_projects_with(home, |p| pass.read(p));
    cache.projects = pass.finish(all.is_ok());
    let all = all?;
    let dirs: Vec<PathBuf> =
        all.iter().filter(|p| p.archived().is_none() || keep == Some(p.name.as_str())).map(Project::tasks_dir).collect();
    cache.tasks.retain(|d, _| dirs.contains(d));
    Ok(all)
}

impl Tracker {
    /// `load` for display only: cards unchanged on disk come from `cache`.
    pub fn load_cached(project: Project, cache: &mut CardCache) -> Result<Tracker> {
        let _s = crate::trace::span("card.load").min_ms(15);
        let td = project.tasks_dir();
        let mut pass = Pass::new(cache.tasks.entry(td.clone()).or_default(), &mut cache.reads);
        let cards = store::read_cards(&td, |p| pass.read(p));
        let files = pass.finish(cards.is_ok());
        cache.tasks.insert(td, files);
        Ok(Tracker { project, cards: cards? })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Home(PathBuf);

    impl Home {
        fn new(tag: &str) -> Home {
            let dir = std::env::temp_dir().join(format!("tf-cache-{tag}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            let h = Home(dir);
            h.project("p", "");
            h
        }
        fn project(&self, name: &str, extra: &str) {
            let pm = self.0.join("projects").join(name).join("PROJECT.md");
            store::write_atomic(&pm, &format!("---\nname: {name}\n{extra}---\n")).unwrap();
        }
        fn path(&self, rel: &str) -> PathBuf {
            self.0.join("projects/p/tasks").join(rel)
        }
        fn card(&self, rel: &str, title: &str) {
            let id = Path::new(rel).file_stem().unwrap().to_string_lossy().into_owned();
            store::write_atomic(&self.path(rel), &format!("---\nid: {id}\ntitle: {title}\n---\n")).unwrap();
        }
        fn load(&self, cache: &mut CardCache) -> Result<Vec<(String, String)>> {
            let p = list_projects_cached_in(&self.0, cache, None)?.into_iter().find(|p| p.name == "p").unwrap();
            Ok(Tracker::load_cached(p, cache)?.cards.iter().map(|c| (c.id(), c.title())).collect())
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn pairs(v: &[(&str, &str)]) -> Vec<(String, String)> {
        v.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
    }

    #[test]
    fn only_changed_files_are_read_again() {
        let h = Home::new("changed");
        let mut c = CardCache::default();
        h.card("T-1.md", "one");
        h.card("T-1/T-1.1.md", "sub");
        assert_eq!(h.load(&mut c).unwrap(), pairs(&[("T-1", "one"), ("T-1.1", "sub")]));
        assert_eq!(c.reads(), 3);
        h.load(&mut c).unwrap();
        assert_eq!(c.reads(), 3, "nothing changed: nothing read");

        h.card("T-1.md", "a longer title");
        assert_eq!(h.load(&mut c).unwrap()[0].1, "a longer title");
        assert_eq!(c.reads(), 4);
        // two quick writes of the same length
        h.card("T-1.md", "aaa");
        h.load(&mut c).unwrap();
        h.card("T-1.md", "bbb");
        assert_eq!(h.load(&mut c).unwrap()[0].1, "bbb");

        h.card("T-2.md", "new");
        assert_eq!(h.load(&mut c).unwrap().len(), 3);
        fs::remove_file(h.path("T-2.md")).unwrap();
        assert_eq!(h.load(&mut c).unwrap().len(), 2);
        // moved to another folder
        fs::create_dir_all(h.path("T-9")).unwrap();
        fs::rename(h.path("T-1/T-1.1.md"), h.path("T-9/T-1.1.md")).unwrap();
        assert_eq!(h.load(&mut c).unwrap(), pairs(&[("T-1", "bbb"), ("T-1.1", "sub")]));
        assert_eq!(c.tasks.values().next().unwrap().len(), 2, "gone paths are forgotten");

        // an archived card
        store::write_atomic(&h.path("T-1.md"), "---\nid: T-1\ntitle: bbb\narchived: 2026-01-01\n---\n").unwrap();
        let p = list_projects_cached_in(&h.0, &mut c, None).unwrap().remove(0);
        assert_eq!(Tracker::load_cached(p, &mut c).unwrap().archived().count(), 1);
    }

    #[test]
    fn a_broken_card_fails_and_recovers() {
        let h = Home::new("broken");
        let mut c = CardCache::default();
        h.card("T-1.md", "one");
        h.card("T-2.md", "two");
        h.load(&mut c).unwrap();
        fs::write(h.path("T-2.md"), "no frontmatter").unwrap();
        assert!(h.load(&mut c).is_err());
        assert!(h.load(&mut c).is_err(), "a failure is not kept");
        let reads = c.reads();
        h.card("T-2.md", "fixed");
        assert_eq!(h.load(&mut c).unwrap(), pairs(&[("T-1", "one"), ("T-2", "fixed")]));
        assert_eq!(c.reads(), reads + 1);
    }

    #[test]
    fn cards_of_archived_and_removed_projects_are_forgotten() {
        let h = Home::new("projects");
        let mut c = CardCache::default();
        h.card("T-1.md", "one");
        h.load(&mut c).unwrap();
        h.project("p", "archived: 2026-01-01\n");
        // listed, and its cards stay only while it is the selected one
        assert_eq!(list_projects_cached_in(&h.0, &mut c, Some("p")).unwrap().len(), 1);
        assert_eq!(c.tasks.len(), 1);
        assert_eq!(list_projects_cached_in(&h.0, &mut c, None).unwrap().len(), 1);
        assert!(c.tasks.is_empty());
        h.project("p", "");
        assert_eq!(h.load(&mut c).unwrap().len(), 1);
        fs::remove_dir_all(h.0.join("projects/p")).unwrap();
        assert!(list_projects_cached_in(&h.0, &mut c, None).unwrap().is_empty());
        assert!(c.tasks.is_empty() && c.projects.is_empty());
    }
}
